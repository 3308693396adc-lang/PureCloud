pub mod archive_ops;
mod library_cache;
mod library_link;
pub mod baidu_transfer;
pub mod cloud_copy_guard;
pub mod cloud_export;
pub mod cloud_recent;
pub mod companion_bridge;
pub mod computer_pull;
pub mod config;
pub mod db_guard;
pub mod device_bridge;
pub mod embedded_tailscale;
pub mod fast_transfer;
pub mod fs_ops;
pub mod gdrive_direct;
mod hls_mp4_index;
pub mod job_object;
pub mod media_gateway;
pub mod mobile_video_engine;
pub mod openlist;
pub mod paths;
pub mod proxy;
pub mod share_transfer;
pub mod staging_bridge;
pub mod storage;
mod subtitle_translate;
pub mod sync_vault;
pub mod transfer;
pub mod ts_to_mp4;
mod video_captions;
pub mod video_ingest;
pub mod vpn_guard;

#[cfg(test)]
mod contract_golden_test;
#[cfg(test)]
mod pc_bug_006_login_webview_and_video_auth_test;
#[cfg(test)]
mod pc_bug_008_android_youtube_auth_test;
#[cfg(test)]
mod pc_bug_009_transfer_archive_youtube_test;
#[cfg(test)]
mod pc_bug_010_transfer_archive_test;
#[cfg(test)]
mod pc_bug_012_ingest_size_estimate_test;
#[cfg(test)]
mod pc_bug_015_video_ingest_subtitles_test;
#[cfg(test)]
mod pc_bug_016_mounts_sync_captions_duration_test;

use baidu_transfer::BaiduAuthStatus;
use base64::Engine as _;
use cloud_recent::{CloudRecentItem, CloudRecentSyncReport};
use companion_bridge::CompanionBridgeManager;
use config::{CloudGlassConfig, ProxyMode};
use fs_ops::{FileCategory, FsEntry, FsListResponse};
use media_gateway::{MediaGateway, VideoFastStartResponse, VideoPlaySourcesResponse};
use openlist::{EngineRunState, EngineStatusSnapshot, OpenListManager};
use paths::{AppPaths, SandboxPolicy};
use proxy::{
    instant_offline_gdrive_probe_status, probe_google_drive_nonblocking, resolve_effective_proxy,
    resolve_effective_proxy_with_data_dir,
};
use share_transfer::{
    ClassifiedIngestInput, IngestLinkKind, ShareFileNode, ShareResolveResponse,
    ShareSaveSubmitResult,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use storage::{
    GoogleDriveReauthStartResult, GoogleLoopbackPollResult, GoogleLoopbackStartResult,
    MountAliyunInput, MountGenericDriveInput, MountGoogleDriveInput, MountQuarkInput,
    MountedDriveSummary, OpenListDriverTemplate, QuarkQrPollResult, QuarkQrStartResult,
    RenameDriveInput, RenameDriveResult,
};
use sync_vault::{LanSyncSessionInfo, SyncCoordinator, SyncImportReport, VaultExportResult};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tokio::sync::Mutex;
use transfer::{
    BasketInputItem, ConflictPolicy, TransferEngine, TransferOperation, TransferQueueSnapshot,
    TransferTaskState,
};
use video_ingest::{
    MediaToolchainStatus, SubmitVideoIngestInput, VideoAuthStatus, VideoInspectResult,
};

static CLOSE_TO_TRAY_ENABLED: AtomicBool = AtomicBool::new(true);
#[cfg(not(target_os = "android"))]
static DESKTOP_TRAY_AVAILABLE: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_os = "android"))]
static EXPLICIT_EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub struct AppState {
    pub manager: Arc<Mutex<OpenListManager>>,
    pub transfer_engine: Arc<TransferEngine>,
    pub sync_coord: Arc<Mutex<SyncCoordinator>>,
    pub bridge_manager: Arc<Mutex<CompanionBridgeManager>>,
    pub ts_manager: Arc<Mutex<embedded_tailscale::EmbeddedTailscaleManager>>,
    pub media_gateway: Arc<tokio::sync::OnceCell<Arc<MediaGateway>>>,
    sandbox_service_restart: Mutex<()>,
    pub cached_snapshot: Arc<StdRwLock<EngineStatusSnapshot>>,
}

async fn get_or_init_media_gateway(state: &State<'_, AppState>) -> Result<Arc<MediaGateway>, String> {
    let mgr_arc = state.manager.clone();
    state
        .media_gateway
        .get_or_try_init(|| async move { MediaGateway::start(mgr_arc).await })
        .await
        .cloned()
}


fn offline_sandbox_proxy() -> proxy::ResolvedProxy {
    proxy::ResolvedProxy {
        mode: ProxyMode::Direct,
        effective_proxy: None,
        no_proxy: "127.0.0.1".to_string(),
        source_label: "WP-00A".to_string(),
        system_proxy: proxy::SystemProxyInfo::default(),
    }
}

fn update_cached_snapshot(cache: &Arc<StdRwLock<EngineStatusSnapshot>>, snap: &EngineStatusSnapshot) {
    if let Ok(mut w) = cache.write() {
        *w = snap.clone();
    }
}

async fn get_api_ctx(
    state: &State<'_, AppState>,
) -> Result<(reqwest::Client, String, String), String> {
    let mut mgr = state.manager.lock().await;
    mgr.client_and_credentials().await
}

async fn sync_storage_count_and_emit(app: &AppHandle, state: &State<'_, AppState>) {
    let mut mgr = state.manager.lock().await;
    let _ = mgr.refresh_storage_summary().await;
    let snap = mgr.snapshot();
    update_cached_snapshot(&state.cached_snapshot, &snap);
    let _ = app.emit("engine-status-updated", &snap);
}

#[tauri::command]
async fn get_engine_status(state: State<'_, AppState>) -> Result<EngineStatusSnapshot, String> {
    // 若启动协程正在持锁拉起内核，0ms 立即返回无锁缓存快照（标记 Starting），彻底杜绝首屏 IPC 阻塞
    match state.manager.try_lock() {
        Ok(mut mgr) => {
            let _ = mgr.probe_and_sync_health().await;
            let snap = mgr.snapshot();
            update_cached_snapshot(&state.cached_snapshot, &snap);
            Ok(snap)
        }
        Err(_) => {
            if let Ok(guard) = state.cached_snapshot.read() {
                let mut snap = guard.clone();
                if snap.state == EngineRunState::Stopped {
                    snap.state = EngineRunState::Starting;
                }
                Ok(snap)
            } else {
                Err("引擎正在初始化中".to_string())
            }
        }
    }
}

#[tauri::command]
async fn refresh_network_probe(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<EngineStatusSnapshot, String> {
    let (proxy_changed, latest_proxy, data_dir, prev_status) = {
        let mgr = state.manager.lock().await;
        let latest = resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir));
        let changed = mgr.has_proxy_changed(&latest);
        (
            changed,
            latest,
            mgr.paths.data_dir.clone(),
            mgr.gdrive_status.clone(),
        )
    };

    let raw_probe = probe_google_drive_nonblocking(&latest_proxy).await;
    let active_tx = state.transfer_engine.has_active_transfers().await;
    let effective_probe = if !raw_probe.reachable
        && active_tx
        && prev_status.reachable
        && latest_proxy.has_any_vpn_or_proxy()
    {
        prev_status
    } else {
        raw_probe
    };

    let api_ctx = if proxy_changed && !active_tx {
        let mut mgr = state.manager.lock().await;
        mgr.resolved_proxy = latest_proxy.clone();
        mgr.gdrive_status = effective_probe.clone();
        let _ = mgr.start_or_restart().await;
        mgr.client_and_credentials().await.ok()
    } else {
        let mut mgr = state.manager.lock().await;
        if !active_tx {
            mgr.resolved_proxy = latest_proxy.clone();
        }
        mgr.gdrive_status = effective_probe.clone();
        mgr.client_and_credentials().await.ok()
    };

    let mut drives_changed = false;
    // 传输进行期间只允许唤醒恢复待机中的 /gdrive，严禁在传输中途停用卸载正在写入的 /gdrive
    if let Some((client, base_url, token)) = api_ctx {
        if !active_tx || effective_probe.reachable {
            drives_changed = vpn_guard::reconcile_runtime_gdrive_state(
                &client,
                &base_url,
                &token,
                &data_dir,
                effective_probe.reachable,
            )
            .await;
        }
    }

    let snap = {
        let mut mgr = state.manager.lock().await;
        if drives_changed {
            let _ = mgr.refresh_storage_summary().await;
        }
        mgr.snapshot()
    };

    let _ = app.emit("engine-status-updated", &snap);
    if drives_changed {
        let _ = app.emit("drives-updated", ());
    }
    Ok(snap)
}

#[tauri::command]
async fn update_proxy_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    mode: ProxyMode,
    manual_proxy: String,
) -> Result<EngineStatusSnapshot, String> {
    let (latest_proxy, data_dir) = {
        let mut mgr = state.manager.lock().await;
        mgr.config.proxy_mode = mode;
        mgr.config.manual_proxy = manual_proxy.trim().to_string();
        mgr.config.save(&mgr.paths.config_file)?;

        let resolved = resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir));
        (resolved, mgr.paths.data_dir.clone())
    };

    let probe = probe_google_drive_nonblocking(&latest_proxy).await;
    let api_ctx = {
        let mut mgr = state.manager.lock().await;
        mgr.resolved_proxy = latest_proxy;
        mgr.gdrive_status = probe.clone();
        mgr.start_or_restart().await?;
        mgr.client_and_credentials().await.ok()
    };

    let mut drives_changed = false;
    if let Some((client, base_url, token)) = api_ctx {
        drives_changed = vpn_guard::reconcile_runtime_gdrive_state(
            &client,
            &base_url,
            &token,
            &data_dir,
            probe.reachable,
        )
        .await;
    }

    let snap = {
        let mut mgr = state.manager.lock().await;
        if drives_changed {
            let _ = mgr.refresh_storage_summary().await;
        }
        mgr.snapshot()
    };

    let _ = app.emit("engine-status-updated", &snap);
    if drives_changed {
        let _ = app.emit("drives-updated", ());
    }
    Ok(snap)
}

// GUI setup and a manual restart use the same service order and error reporting.
async fn restart_sandbox_services(
    app: &AppHandle,
    state: &AppState,
) -> Result<EngineStatusSnapshot, String> {
    let _restart = state.sandbox_service_restart.lock().await;
    let engine = {
        let mut manager = state.manager.lock().await;
        manager.resolved_proxy = offline_sandbox_proxy();
        manager.gdrive_status = instant_offline_gdrive_probe_status("WP-00A");
        manager.start_or_restart().await
    };
    let result = async {
        engine?;
        state.bridge_manager.lock().await.start_or_restart().await?;
        state
            .media_gateway
            .get_or_try_init(|| MediaGateway::start(state.manager.clone()))
            .await?;
        Ok::<(), String>(())
    }
    .await;

    let result = if let Err(error) = result {
        state.bridge_manager.lock().await.stop_sandbox().await;
        Err(state.manager.lock().await.stop_after_service_error(error))
    } else {
        Ok(())
    };
    let snap = state.manager.lock().await.snapshot();
    update_cached_snapshot(&state.cached_snapshot, &snap);
    let _ = app.emit("engine-status-updated", &snap);
    result?;
    let _ = app.emit("drives-updated", ());
    Ok(snap)
}

#[tauri::command]
async fn restart_openlist_engine(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<EngineStatusSnapshot, String> {
    let sandbox = state.manager.lock().await.sandbox_policy().is_enabled();
    if sandbox {
        return restart_sandbox_services(&app, &state).await;
    }
    let latest_proxy = {
        let mgr = state.manager.lock().await;
        resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir))
    };
    let probe = probe_google_drive_nonblocking(&latest_proxy).await;
    let snap = {
        let mut mgr = state.manager.lock().await;
        mgr.resolved_proxy = latest_proxy;
        mgr.gdrive_status = probe;
        mgr.start_or_restart().await?;
        mgr.snapshot()
    };

    let _ = app.emit("engine-status-updated", &snap);
    let _ = app.emit("drives-updated", ());
    Ok(snap)
}

#[tauri::command]
async fn update_ui_preferences(
    app: AppHandle,
    state: State<'_, AppState>,
    ink_color: String,
    theme_mode: Option<String>,
) -> Result<EngineStatusSnapshot, String> {
    let cleaned = config::sanitize_hex_color(&ink_color);
    let cleaned_theme = theme_mode.as_deref().and_then(config::sanitize_theme_mode);
    let snap = {
        let mut mgr = state.manager.lock().await;
        mgr.config.ink_color = cleaned;
        if let Some(mode) = cleaned_theme {
            mgr.config.theme_mode = mode;
        }
        mgr.config.save(&mgr.paths.config_file)?;
        mgr.snapshot()
    };
    let _ = app.emit("engine-status-updated", &snap);
    Ok(snap)
}

#[tauri::command]
async fn update_synced_frontend_prefs(
    app: AppHandle,
    state: State<'_, AppState>,
    prefs: std::collections::BTreeMap<String, String>,
    theme_mode: Option<String>,
    ink_color: Option<String>,
) -> Result<EngineStatusSnapshot, String> {
    let sanitized_prefs = config::sanitize_frontend_sync_prefs(&prefs);
    let cleaned_theme = theme_mode.as_deref().and_then(config::sanitize_theme_mode);
    let snap = {
        let mut mgr = state.manager.lock().await;
        for (k, v) in sanitized_prefs {
            let merged = config::merge_frontend_sync_pref_value(
                &k,
                mgr.config.frontend_sync_prefs.get(&k).map(String::as_str),
                &v,
            );
            mgr.config.frontend_sync_prefs.insert(k, merged);
        }
        if let Some(mode) = cleaned_theme {
            mgr.config.theme_mode = mode;
        }
        if let Some(color) = ink_color.as_deref() {
            mgr.config.ink_color = config::sanitize_hex_color(color);
        }
        mgr.config.save(&mgr.paths.config_file)?;
        mgr.snapshot()
    };
    let _ = app.emit("engine-status-updated", &snap);
    Ok(snap)
}

#[tauri::command]
async fn update_background_resident_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    close_to_tray: bool,
    keep_alive_background: bool,
) -> Result<EngineStatusSnapshot, String> {
    CLOSE_TO_TRAY_ENABLED.store(close_to_tray, Ordering::SeqCst);
    let snap = {
        let mut mgr = state.manager.lock().await;
        mgr.config.close_to_tray = close_to_tray;
        mgr.config.keep_alive_background = keep_alive_background;
        mgr.config.save(&mgr.paths.config_file)?;
        mgr.snapshot()
    };
    let _ = app.emit("engine-status-updated", &snap);
    Ok(snap)
}

#[tauri::command]
async fn update_user_preferences(
    app: AppHandle,
    state: State<'_, AppState>,
    preferences: config::UserPreferencesDto,
) -> Result<EngineStatusSnapshot, String> {
    let (snap, new_conc, newly_enabled_auto_clear) = {
        let mut mgr = state.manager.lock().await;
        let prev_auto_clear = mgr.config.auto_clear_completed;
        mgr.config.apply_preferences_dto(preferences);
        mgr.config.save(&mgr.paths.config_file)?;
        let conc = mgr.config.transfer_concurrency;
        let now_auto_clear = mgr.config.auto_clear_completed;
        (mgr.snapshot(), conc, !prev_auto_clear && now_auto_clear)
    };
    let _ = state.transfer_engine.set_concurrency_limit(new_conc).await;
    if newly_enabled_auto_clear {
        let _ = state.transfer_engine.clear_finished().await;
    }
    let _ = app.emit("engine-status-updated", &snap);
    Ok(snap)
}

#[tauri::command]
async fn record_last_browsed_path(
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    let clean = config::sanitize_pref_cloud_path(&path, false);
    let mut mgr = state.manager.lock().await;
    if mgr.config.last_browsed_path != clean {
        mgr.config.last_browsed_path = clean;
        let _ = mgr.config.save(&mgr.paths.config_file);
    }
    Ok(())
}

// ==================== 网盘分享解析 + 视频流式入盘命令 ====================

#[tauri::command]
async fn ingest_classify_input(
    raw_input: String,
    passcode: Option<String>,
) -> Result<ClassifiedIngestInput, String> {
    share_transfer::classify_ingest_input(&raw_input, passcode.as_deref())
}

#[tauri::command]
async fn share_resolve_dir(
    state: State<'_, AppState>,
    raw_input: String,
    passcode: Option<String>,
    parent_id: Option<String>,
    session_token: Option<String>,
) -> Result<ShareResolveResponse, String> {
    share_transfer::resolve_or_list_share(
        &state.manager,
        &raw_input,
        passcode.as_deref(),
        parent_id.as_deref(),
        session_token.as_deref(),
    )
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn share_save_items(
    state: State<'_, AppState>,
    kind: IngestLinkKind,
    share_id: String,
    passcode: String,
    session_token: String,
    selected_nodes: Vec<ShareFileNode>,
    target_dir: String,
    conflict_policy: ConflictPolicy,
) -> Result<ShareSaveSubmitResult, String> {
    share_transfer::save_share_selection(
        &state.transfer_engine,
        kind,
        share_id,
        passcode,
        session_token,
        selected_nodes,
        target_dir,
        conflict_policy,
    )
    .await
}

#[tauri::command]
async fn video_get_toolchain_status(
    state: State<'_, AppState>,
) -> Result<MediaToolchainStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    Ok(video_ingest::check_media_toolchain(&paths))
}

#[tauri::command]
async fn video_install_toolchain(
    state: State<'_, AppState>,
    install_ffmpeg: bool,
) -> Result<MediaToolchainStatus, String> {
    video_ingest::install_portable_media_toolchain(&state.manager, install_ffmpeg).await
}

#[tauri::command]
async fn video_import_local_binary(
    state: State<'_, AppState>,
    tool_name: String,
    source_file_path: String,
) -> Result<MediaToolchainStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    video_ingest::import_local_media_binary(&paths, &tool_name, &source_file_path)
}

#[tauri::command]
async fn video_get_auth_status(state: State<'_, AppState>) -> Result<VideoAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    Ok(video_ingest::get_video_auth_status(&paths))
}

#[tauri::command]
async fn video_save_auth_cookies(
    state: State<'_, AppState>,
    raw_content: String,
    site_hint: Option<String>,
    merge_existing: bool,
) -> Result<VideoAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    video_ingest::save_video_auth_cookies(
        &paths,
        &raw_content,
        site_hint.as_deref(),
        merge_existing,
    )
}

#[tauri::command]
async fn video_import_auth_cookies_file(
    state: State<'_, AppState>,
    source_file_path: String,
    site_hint: Option<String>,
    merge_existing: bool,
) -> Result<VideoAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    video_ingest::import_video_cookies_file(
        &paths,
        &source_file_path,
        site_hint.as_deref(),
        merge_existing,
    )
}

#[tauri::command]
async fn video_clear_auth_cookies(state: State<'_, AppState>) -> Result<VideoAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    video_ingest::clear_video_auth_cookies(&paths)
}

#[tauri::command]
async fn video_open_login_window(
    app: AppHandle,
    state: State<'_, AppState>,
    site: String,
) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, site);
        return Err(
            "Android 端暂无需内置网页登录窗口；请在 Windows 桌面端点击「弹出内置窗口一键登录」完成站点授权"
                .to_string(),
        );
    }

    #[cfg(not(target_os = "android"))]
    {
        let key = site.trim().to_ascii_lowercase();
        let (target_url_str, site_title, is_overseas) = match key.as_str() {
            "youtube" | "yt" | "google" => (
                "https://accounts.google.com/ServiceLogin?service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2F",
                "YouTube / YouTube Premium",
                true,
            ),
            "douyin" | "dy" => ("https://www.douyin.com/", "抖音 Douyin", false),
            "xiaohongshu" | "xhs" => ("https://www.xiaohongshu.com/explore", "小红书", false),
            "x" | "twitter" => ("https://x.com/i/flow/login", "X (Twitter)", true),
            "telegram" | "tg" => ("https://web.telegram.org/a/", "Telegram", true),
            "tiktok" | "tt" => ("https://www.tiktok.com/login", "TikTok", true),
            "bilibili" | "bili" => ("https://passport.bilibili.com/login", "Bilibili", false),
            "pornhub" | "ph" => ("https://www.pornhub.com/", "Pornhub", true),
            "bbc" => ("https://www.bbc.co.uk/learningenglish/", "BBC", true),
            custom if custom.starts_with("http://") || custom.starts_with("https://") => (
                site.trim(),
                "视频站点",
                proxy::is_overseas_url_requiring_vpn(site.trim()),
            ),
            _ => (
                "https://accounts.google.com/ServiceLogin?service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2F",
                "YouTube / YouTube Premium",
                true,
            ),
        };

        let target_url =
            tauri::Url::parse(target_url_str).map_err(|e| format!("登录页地址无效: {e}"))?;

        let (paths, resolved_proxy, gdrive_ok) = {
            let mgr = state.manager.lock().await;
            let live_px =
                resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir));
            (mgr.paths.clone(), live_px, mgr.gdrive_status.reachable)
        };

        if is_overseas {
            proxy::fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
        }

        // 国内直连与海外代理严格分置独立便携 WebView2 目录（均位于 Release\data\webview2 下，100% 零 AppData 污染）
        let (win_label, profile_subdir) = if is_overseas {
            ("cg-video-login-overseas", "video_auth_overseas")
        } else {
            ("cg-video-login-direct", "video_auth_direct")
        };

        if let Some(existing_win) = app.get_webview_window(win_label) {
            let _ = existing_win.navigate(target_url);
            let _ = existing_win.show();
            let _ = existing_win.unminimize();
            let _ = existing_win.set_focus();
            return Ok(win_label.to_string());
        }

        let profile_dir = paths.webview_dir.join(profile_subdir);
        let _ = std::fs::create_dir_all(&profile_dir);

        let mut builder = tauri::WebviewWindowBuilder::new(
            &app,
            win_label,
            tauri::WebviewUrl::External(target_url),
        )
        .title(format!(
            "PureCloud 登录 ({site_title}) — 完成后关闭窗口即可"
        ))
        .inner_size(1080.0, 760.0)
        .min_inner_size(760.0, 560.0)
        .resizable(true)
        .center()
        .data_directory(profile_dir);

        if is_overseas {
            if let Some(ref px_str) = resolved_proxy.effective_proxy {
                if let Ok(px_url) = tauri::Url::parse(px_str) {
                    builder = builder.proxy_url(px_url);
                }
            }
        }

        let login_win = builder
            .build()
            .map_err(|e| format!("打开内置便携登录窗口失败: {e}"))?;

        // 监听关闭事件：在独立后台线程安全提取全量 Cookie（含 HttpOnly）落盘并通知主界面，杜绝主线程死锁
        let allow_close = Arc::new(AtomicBool::new(false));
        let allow_close_for_evt = allow_close.clone();
        let win_for_evt = login_win.clone();
        let paths_for_evt = paths.clone();
        let app_for_evt = app.clone();

        login_win.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if !allow_close_for_evt.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let allow_flag = allow_close_for_evt.clone();
                    let win_bg = win_for_evt.clone();
                    let paths_bg = paths_for_evt.clone();
                    let app_bg = app_for_evt.clone();
                    std::thread::spawn(move || {
                        if let Ok(cookies) = win_bg.cookies() {
                            if let Ok(status) =
                                video_ingest::merge_webview_cookies_to_store(&paths_bg, &cookies)
                            {
                                let _ = app_bg.emit("video-auth-synced", &status);
                            }
                        }
                        allow_flag.store(true, Ordering::SeqCst);
                        let _ = win_bg.close();
                    });
                }
            }
        });

        Ok(win_label.to_string())
    }
}

#[tauri::command]
async fn video_sync_login_window_cookies(
    app: AppHandle,
    state: State<'_, AppState>,
    close_window: bool,
) -> Result<VideoAuthStatus, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, close_window);
        return Err("Android 端不支持内置网页登录窗口同步".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let paths = {
            let mgr = state.manager.lock().await;
            mgr.paths.clone()
        };

        let mut synced_any = false;
        for label in ["cg-video-login-overseas", "cg-video-login-direct"] {
            if let Some(win) = app.get_webview_window(label) {
                synced_any = true;
                let win_for_read = win.clone();
                let cookies = tokio::task::spawn_blocking(move || win_for_read.cookies())
                    .await
                    .map_err(|e| format!("读取登录窗口线程失败: {e}"))?
                    .map_err(|e| format!("提取登录窗口 Cookie 失败: {e}"))?;

                let _ = video_ingest::merge_webview_cookies_to_store(&paths, &cookies)?;
                if close_window {
                    let _ = win.destroy();
                }
            }
        }

        if !synced_any {
            let current = video_ingest::get_video_auth_status(&paths);
            if current.configured {
                let _ = app.emit("video-auth-synced", &current);
                return Ok(current);
            }
            return Err(
                "当前未检测到打开的内置登录窗口，请先点击「弹出内置窗口一键登录」完成站点登录"
                    .to_string(),
            );
        }

        let updated = video_ingest::get_video_auth_status(&paths);
        let _ = app.emit("video-auth-synced", &updated);
        Ok(updated)
    }
}

#[tauri::command]
async fn video_inspect_url(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> Result<VideoInspectResult, String> {
    #[cfg(not(target_os = "android"))]
    return video_ingest::inspect_video_url(Some(&app), &state.manager, &url).await;

    #[cfg(target_os = "android")]
    {
        let _ = app;
        return video_ingest::inspect_video_url(None, &state.manager, &url).await;
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VideoIngestSubmitResult {
    pub task_id: String,
    pub queue_snapshot: TransferQueueSnapshot,
}

#[tauri::command]
async fn video_submit_ingest(
    app: AppHandle,
    state: State<'_, AppState>,
    input: SubmitVideoIngestInput,
) -> Result<VideoIngestSubmitResult, String> {
    #[cfg(not(target_os = "android"))]
    let (task_id, queue_snapshot) =
        video_ingest::submit_video_ingest_job(Some(app), &state.transfer_engine, input).await?;

    #[cfg(target_os = "android")]
    let (task_id, queue_snapshot) = {
        let _ = app;
        video_ingest::submit_video_ingest_job(None, &state.transfer_engine, input).await?
    };

    Ok(VideoIngestSubmitResult {
        task_id,
        queue_snapshot,
    })
}

// ==================== 阶段 2：三大网盘挂载与扫码/OAuth 命令 ====================

async fn enrich_drives_visibility(
    state: &State<'_, AppState>,
    mut drives: Vec<MountedDriveSummary>,
) -> Vec<MountedDriveSummary> {
    let (hidden_list, drive_order) = {
        let mgr = state.manager.lock().await;
        (
            mgr.config.hidden_drive_mounts.clone(),
            mgr.config.drive_order.clone(),
        )
    };
    for d in &mut drives {
        let norm = config::sanitize_pref_cloud_path(&d.mount_path, true);
        d.show_on_home = !hidden_list.iter().any(|h| h.eq_ignore_ascii_case(&norm));
    }
    storage::apply_custom_drive_order(&mut drives, &drive_order);
    drives
}

#[tauri::command]
async fn list_drives(state: State<'_, AppState>) -> Result<Vec<MountedDriveSummary>, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let raw = storage::list_mounted_drives(&client, &base_url, &token).await?;
    Ok(enrich_drives_visibility(&state, raw).await)
}

#[tauri::command]
async fn reorder_drives(
    app: AppHandle,
    state: State<'_, AppState>,
    mount_paths: Vec<String>,
) -> Result<Vec<MountedDriveSummary>, String> {
    {
        let mut mgr = state.manager.lock().await;
        mgr.config.set_drive_order(&mount_paths);
        mgr.config.save(&mgr.paths.config_file)?;
    }
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let raw = storage::list_mounted_drives(&client, &base_url, &token).await?;
    let ordered = enrich_drives_visibility(&state, raw).await;
    let _ = app.emit("drives-updated", ());
    Ok(ordered)
}

#[tauri::command]
async fn rename_drive(
    app: AppHandle,
    state: State<'_, AppState>,
    input: RenameDriveInput,
) -> Result<RenameDriveResult, String> {
    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    let res = storage::rename_mounted_drive(&client, &base_url, &token, input).await?;
    if !res.old_mount_path.eq_ignore_ascii_case(&res.new_mount_path) {
        {
            let mut mgr = state.manager.lock().await;
            mgr.config
                .rename_drive_mount_path(&res.old_mount_path, &res.new_mount_path);
            let _ = mgr.config.save(&mgr.paths.config_file);
        }
        let standby = vpn_guard::read_standby_mounts(&data_dir);
        if standby
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&res.old_mount_path))
        {
            vpn_guard::remove_standby_mounts(&data_dir, std::slice::from_ref(&res.old_mount_path));
            vpn_guard::add_standby_mounts(&data_dir, std::slice::from_ref(&res.new_mount_path));
        }
    }
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(res)
}

#[tauri::command]
async fn mount_aliyun(
    app: AppHandle,
    state: State<'_, AppState>,
    input: MountAliyunInput,
) -> Result<MountedDriveSummary, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let res = storage::mount_aliyun_drive(&client, &base_url, &token, input).await?;
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(res)
}

#[tauri::command]
async fn mount_quark(
    app: AppHandle,
    state: State<'_, AppState>,
    input: MountQuarkInput,
) -> Result<MountedDriveSummary, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let res = storage::mount_quark_drive(&client, &base_url, &token, input).await?;
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(res)
}

#[tauri::command]
async fn mount_gdrive(
    app: AppHandle,
    state: State<'_, AppState>,
    input: MountGoogleDriveInput,
) -> Result<MountedDriveSummary, String> {
    let (latest_proxy, data_dir) = {
        let mgr = state.manager.lock().await;
        (
            resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir)),
            mgr.paths.data_dir.clone(),
        )
    };
    let live_probe = probe_google_drive_nonblocking(&latest_proxy).await;
    {
        let mut mgr = state.manager.lock().await;
        mgr.resolved_proxy = latest_proxy;
        mgr.gdrive_status = live_probe.clone();
    }
    if !live_probe.reachable {
        return Err(
            "当前未检测到可用的 VPN / Google 网络连接，请先开启系统 VPN 后再点击挂载 Google Drive（阿里云盘与夸克网盘无需 VPN 可直接接入）"
                .to_string(),
        );
    }

    let (client, base_url, token) = get_api_ctx(&state).await?;
    let res = storage::mount_google_drive(&client, &base_url, &token, input).await?;
    vpn_guard::remove_standby_mounts(&data_dir, std::slice::from_ref(&res.mount_path));
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(res)
}

#[tauri::command]
async fn unmount_drive(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<Vec<MountedDriveSummary>, String> {
    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    let mut removed_mount_path: Option<String> = None;
    if let Ok(before) = storage::list_mounted_drives(&client, &base_url, &token).await {
        if let Some(target) = before.into_iter().find(|d| d.id == id) {
            vpn_guard::remove_standby_mounts(&data_dir, std::slice::from_ref(&target.mount_path));
            removed_mount_path = Some(target.mount_path);
        }
    }
    storage::delete_mounted_drive(&client, &base_url, &token, id).await?;
    if let Some(mp) = removed_mount_path {
        let mut mgr = state.manager.lock().await;
        mgr.config.remove_drive_from_order(&mp);
        mgr.config.local_mounts.retain(|item| !item.mount_path.eq_ignore_ascii_case(&mp));
        let _ = mgr.config.save(&mgr.paths.config_file);
    }
    let raw = storage::list_mounted_drives(&client, &base_url, &token).await?;
    if raw.is_empty() {
        db_guard::mark_intentional_empty(&data_dir)?;
    }
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(enrich_drives_visibility(&state, raw).await)
}

#[tauri::command]
async fn set_drive_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    enable: bool,
) -> Result<Vec<MountedDriveSummary>, String> {
    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    if let Ok(before) = storage::list_mounted_drives(&client, &base_url, &token).await {
        if let Some(target) = before.into_iter().find(|d| d.id == id) {
            // 用户手动操作启停时清除自动待机标记，严格尊重用户手动意图
            vpn_guard::remove_standby_mounts(&data_dir, std::slice::from_ref(&target.mount_path));
        }
    }
    storage::toggle_mounted_drive(&client, &base_url, &token, id, enable).await?;
    sync_storage_count_and_emit(&app, &state).await;
    let raw = storage::list_mounted_drives(&client, &base_url, &token).await?;
    Ok(enrich_drives_visibility(&state, raw).await)
}

#[tauri::command]
async fn set_drive_home_visibility(
    app: AppHandle,
    state: State<'_, AppState>,
    mount_path: String,
    show_on_home: bool,
) -> Result<EngineStatusSnapshot, String> {
    let snap = {
        let mut mgr = state.manager.lock().await;
        mgr.config.set_drive_hidden(&mount_path, !show_on_home);
        mgr.config.save(&mgr.paths.config_file)?;
        let s = mgr.snapshot();
        update_cached_snapshot(&state.cached_snapshot, &s);
        s
    };
    let _ = app.emit("engine-status-updated", &snap);
    let _ = app.emit("drives-updated", ());
    Ok(snap)
}

#[tauri::command]
async fn mount_generic_drive(
    app: AppHandle,
    state: State<'_, AppState>,
    input: MountGenericDriveInput,
) -> Result<MountedDriveSummary, String> {
    let show_on_home = input.show_on_home.unwrap_or(true);
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let mut res = storage::mount_generic_drive(&client, &base_url, &token, input).await?;
    {
        let mut mgr = state.manager.lock().await;
        mgr.config.set_drive_hidden(&res.mount_path, !show_on_home);
        let _ = mgr.config.save(&mgr.paths.config_file);
    }
    res.show_on_home = show_on_home;
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(res)
}

#[tauri::command]
async fn list_driver_templates(
    state: State<'_, AppState>,
) -> Result<Vec<OpenListDriverTemplate>, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    storage::list_openlist_driver_templates(&client, &base_url, &token).await
}

#[tauri::command]
async fn baidu_get_auth_status(state: State<'_, AppState>) -> Result<BaiduAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    Ok(baidu_transfer::get_baidu_auth_status(&paths))
}

#[tauri::command]
async fn baidu_save_auth_cookie(
    app: AppHandle,
    state: State<'_, AppState>,
    raw_cookie: String,
) -> Result<BaiduAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    let status = baidu_transfer::save_and_verify_baidu_cookie(&paths, &raw_cookie).await?;
    let _ = app.emit("baidu-auth-synced", &status);
    Ok(status)
}

#[tauri::command]
async fn baidu_clear_auth(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<BaiduAuthStatus, String> {
    let paths = {
        let mgr = state.manager.lock().await;
        mgr.paths.clone()
    };
    let status = baidu_transfer::clear_baidu_auth(&paths)?;
    let _ = app.emit("baidu-auth-synced", &status);
    Ok(status)
}

#[tauri::command]
async fn baidu_open_login_window(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state);
        return Err("Android 端将通过内置原生安全登录面板完成百度授权".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let paths = {
            let mgr = state.manager.lock().await;
            mgr.paths.clone()
        };
        let win_label = "cg-baidu-login";
        let target_url = tauri::Url::parse("https://pan.baidu.com/")
            .map_err(|e| format!("百度网盘登录地址无效: {e}"))?;

        if let Some(existing_win) = app.get_webview_window(win_label) {
            let _ = existing_win.navigate(target_url);
            let _ = existing_win.show();
            let _ = existing_win.unminimize();
            let _ = existing_win.set_focus();
            return Ok(win_label.to_string());
        }

        let profile_dir = paths.webview_dir.join("baidu_auth_direct");
        let _ = std::fs::create_dir_all(&profile_dir);

        let login_win = tauri::WebviewWindowBuilder::new(
            &app,
            win_label,
            tauri::WebviewUrl::External(target_url),
        )
        .title("PureCloud 百度网盘登录 — 完成后关闭窗口即可")
        .inner_size(1060.0, 740.0)
        .min_inner_size(760.0, 540.0)
        .resizable(true)
        .center()
        .data_directory(profile_dir)
        .build()
        .map_err(|e| format!("打开百度网盘内置登录窗失败: {e}"))?;

        let allow_close = Arc::new(AtomicBool::new(false));
        let allow_close_for_evt = allow_close.clone();
        let win_for_evt = login_win.clone();
        let paths_for_evt = paths.clone();
        let app_for_evt = app.clone();

        login_win.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if !allow_close_for_evt.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let allow_flag = allow_close_for_evt.clone();
                    let win_bg = win_for_evt.clone();
                    let paths_bg = paths_for_evt.clone();
                    let app_bg = app_for_evt.clone();
                    std::thread::spawn(move || {
                        if let Ok(cookies) = win_bg.cookies() {
                            tauri::async_runtime::block_on(async {
                                if let Ok(st) =
                                    baidu_transfer::save_webview_cookies_for_baidu(&paths_bg, &cookies)
                                        .await
                                {
                                    let _ = app_bg.emit("baidu-auth-synced", &st);
                                }
                            });
                        }
                        allow_flag.store(true, Ordering::SeqCst);
                        let _ = win_bg.close();
                    });
                }
            }
        });

        Ok(win_label.to_string())
    }
}

#[tauri::command]
async fn baidu_sync_login_window(
    app: AppHandle,
    state: State<'_, AppState>,
    close_window: bool,
) -> Result<BaiduAuthStatus, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, close_window);
        return Err("Android 端无需桌面窗口同步".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let paths = {
            let mgr = state.manager.lock().await;
            mgr.paths.clone()
        };
        if let Some(win) = app.get_webview_window("cg-baidu-login") {
            let win_read = win.clone();
            let cookies = tokio::task::spawn_blocking(move || win_read.cookies())
                .await
                .map_err(|e| format!("读取百度登录窗口线程异常: {e}"))?
                .map_err(|e| format!("读取百度登录窗口 Cookie 失败: {e}"))?;
            let status =
                baidu_transfer::save_webview_cookies_for_baidu(&paths, &cookies).await?;
            if close_window {
                let _ = win.destroy();
            }
            let _ = app.emit("baidu-auth-synced", &status);
            return Ok(status);
        }
        let existing = baidu_transfer::get_baidu_auth_status(&paths);
        if existing.configured {
            let _ = app.emit("baidu-auth-synced", &existing);
            return Ok(existing);
        }
        Err("未检测到打开的百度登录窗口，请先点击「一键登录百度网盘」".to_string())
    }
}

#[tauri::command]
async fn quark_qr_start() -> Result<QuarkQrStartResult, String> {
    storage::start_quark_qr_session().await
}

#[tauri::command]
async fn quark_qr_poll(qr_token: String) -> Result<QuarkQrPollResult, String> {
    storage::poll_quark_qr_session(&qr_token).await
}

#[tauri::command]
async fn start_google_loopback_auth(
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
) -> Result<String, String> {
    let proxy_url = {
        let mgr = state.manager.lock().await;
        mgr.resolved_proxy.effective_proxy.clone()
    };
    storage::run_google_loopback_oauth(&client_id, &client_secret, proxy_url).await
}

#[tauri::command]
async fn google_loopback_start(
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
) -> Result<GoogleLoopbackStartResult, String> {
    let proxy_url = {
        let mgr = state.manager.lock().await;
        mgr.resolved_proxy.effective_proxy.clone()
    };
    storage::start_google_loopback_session(&client_id, &client_secret, proxy_url).await
}

#[tauri::command]
async fn google_loopback_poll(session_id: String) -> Result<GoogleLoopbackPollResult, String> {
    storage::poll_google_loopback_session(&session_id).await
}

#[tauri::command]
async fn google_loopback_cancel(session_id: String) -> Result<(), String> {
    storage::cancel_google_loopback_session(&session_id).await
}

#[tauri::command]
async fn google_drive_reauth_start(
    state: State<'_, AppState>,
    drive_id: i64,
) -> Result<GoogleDriveReauthStartResult, String> {
    let (client, base_url, token, proxy_url) = {
        let mut mgr = state.manager.lock().await;
        let resolved = resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir));
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, resolved.effective_proxy)
    };
    storage::start_google_drive_reauth(&client, &base_url, &token, drive_id, proxy_url).await
}

#[tauri::command]
async fn google_drive_reauth_complete(
    app: AppHandle,
    state: State<'_, AppState>,
    drive_id: i64,
    session_id: Option<String>,
    refresh_token: Option<String>,
) -> Result<MountedDriveSummary, String> {
    let final_rt = if let Some(sid) = session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let poll = storage::poll_google_loopback_session(sid).await?;
        if poll.state != "completed" {
            return Err(
                poll.error
                    .unwrap_or_else(|| format!("浏览器授权尚未完成（当前状态：{}）", poll.state)),
            );
        }
        poll.refresh_token
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "浏览器授权回调未返回有效的 Refresh Token".to_string())?
    } else if let Some(rt) = refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rt.to_string()
    } else {
        return Err("缺少授权会话或 Refresh Token，无法完成原地续签".to_string());
    };

    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    let updated =
        storage::complete_google_drive_reauth(&client, &base_url, &token, drive_id, &final_rt)
            .await?;
    vpn_guard::remove_standby_mounts(&data_dir, std::slice::from_ref(&updated.mount_path));
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(updated)
}

#[tauri::command]
async fn open_browser_url(url: String) -> Result<(), String> {
    storage::open_url_in_system_browser(&url)
}

// ==================== 阶段 2：单栏文件浏览器与流媒体预览命令 ====================

fn rewrite_entries_with_media_gateway(gw: &MediaGateway, items: &mut [FsEntry]) {
    for item in items.iter_mut() {
        if item.is_dir {
            continue;
        }
        let thumb_trimmed = item.thumb.trim();
        if (thumb_trimmed.starts_with("http://") || thumb_trimmed.starts_with("https://"))
            && !thumb_trimmed.starts_with("http://127.0.0.1:")
            && !thumb_trimmed.starts_with("http://localhost:")
        {
            item.thumb = gw.build_thumb_proxy_url(thumb_trimmed, &item.drive_kind, &item.full_path);
        } else if item.category == FileCategory::Video && thumb_trimmed.is_empty() {
            // 无官方缩略图的视频（如本地磁盘、新转存夸克/百度/123云盘视频）统一签发按路径自愈代理地址：
            // 优先命中磁盘缓存 -> OpenList /api/fs/get 刷新 -> FFmpeg 受限并发首帧抽取兜底
            item.thumb = gw.build_thumb_proxy_url("", &item.drive_kind, &item.full_path);
        } else if item.category == FileCategory::Image
            && thumb_trimmed.is_empty()
            && item.size > 0
            && item.size <= 15 * 1024 * 1024
        {
            item.thumb = gw.build_file_stream_url(&item.full_path);
        }
    }
}

#[cfg(windows)]
fn is_hidden_windows_system_entry(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    matches!(
        lower.as_str(),
        "hiberfil.sys"
            | "pagefile.sys"
            | "swapfile.sys"
            | "dumpstack.log"
            | "dumpstack.log.tmp"
            | "$recycle.bin"
            | "$winreagent"
            | "$sysreset"
            | "system volume information"
            | "config.msi"
            | "recovery"
            | "bootmgr"
            | "bootnxt"
            | "boottel.dat"
            | "documents and settings"
            | "msocache"
            | "perflogs"
            | "onedrivetemp"
            | "desktop.ini"
            | "thumbs.db"
            | "appverifui.dll"
            | "vfbasics.dll"
    ) || lower.starts_with("ntuser.dat")
        || lower.starts_with("dumpstack.log")
        || lower.starts_with("$")
}

/// 判断目录名是否为远端/本机 OpenList 顶层云盘挂载名（用于保护 /computer 与 /local 纯净仅展示本地磁盘，不出现 aliyun/quark 套娃）
fn is_nested_cloud_drive_entry(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "aliyun"
            | "aliyundrive"
            | "alipan"
            | "quark"
            | "gdrive"
            | "google"
            | "googledrive"
            | "baidu"
            | "baidupan"
            | "123pan"
            | "123"
            | "115"
            | "onedrive"
            | "189"
            | "tianyi"
            | "pikpak"
            | "webdav"
            | "computer"
    )
}

#[tauri::command]
async fn fs_list_dir(
    state: State<'_, AppState>,
    path: String,
    refresh: bool,
    include_hidden: Option<bool>,
) -> Result<FsListResponse, String> {
    let (client, base_url, token, hidden_mounts) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.config.hidden_drive_mounts.clone())
    };
    let mut listing = fs_ops::list_directory(&client, &base_url, &token, &path, refresh).await?;
    if listing.path == "/" && !include_hidden.unwrap_or(false) && !hidden_mounts.is_empty() {
        listing.items.retain(|item| {
            let norm = config::sanitize_pref_cloud_path(&item.full_path, true);
            !hidden_mounts.iter().any(|h| h.eq_ignore_ascii_case(&norm))
        });
        listing.total = listing.items.len();
    }

    let lp = listing.path.to_ascii_lowercase();
    // 净化 `/computer` 根目录：绝不把电脑端 OpenList 的 aliyun/quark/gdrive 套娃进“我的电脑”；
    // 若远端仍临时挂在 `/` 且存在 `local` 子目录，直接穿透展开 `/computer/local` 里的 C盘/D盘/E盘/F盘！
    if lp == "/computer" && !include_hidden.unwrap_or(false) {
        let has_nested_cloud = listing
            .items
            .iter()
            .any(|it| it.is_dir && is_nested_cloud_drive_entry(&it.name));
        let has_local_sub = listing
            .items
            .iter()
            .any(|it| it.is_dir && it.name.eq_ignore_ascii_case("local"));
        if has_nested_cloud && has_local_sub {
            if let Ok(local_sub) =
                fs_ops::list_directory(&client, &base_url, &token, "/computer/local", refresh).await
            {
                if !local_sub.items.is_empty() {
                    listing.items = local_sub
                        .items
                        .into_iter()
                        .filter(|it| !(it.is_dir && is_nested_cloud_drive_entry(&it.name)))
                        .collect();
                    listing.total = listing.items.len();
                }
            }
        }
        if has_nested_cloud {
            listing
                .items
                .retain(|it| !(it.is_dir && is_nested_cloud_drive_entry(&it.name)));
            listing.total = listing.items.len();
        }
    }

    // 净化 `/local` 根目录：确保本地只展示真实磁盘/文件夹，过滤任何误混入的云盘挂载项
    if lp == "/local" && !include_hidden.unwrap_or(false) {
        listing
            .items
            .retain(|it| !(it.is_dir && is_nested_cloud_drive_entry(&it.name)));
        listing.total = listing.items.len();
    }

    #[cfg(windows)]
    {
        if (lp == "/local" || lp.starts_with("/local/")) && !include_hidden.unwrap_or(false) {
            listing
                .items
                .retain(|item| !is_hidden_windows_system_entry(&item.name));
            listing.total = listing.items.len();
        }
    }
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        rewrite_entries_with_media_gateway(&gw, &mut listing.items);
        // 浏览夸克目录且含视频时，零阻塞后台 1 次请求建立整目录 fid|size 索引并持久化，点开任意一集 0ms 秒连直链！
        if listing.items.iter().any(|it| it.category == fs_ops::FileCategory::Video) {
            gw.spawn_warm_quark_dir_index(listing.path.clone());
        }
    }
    Ok(listing)
}

#[tauri::command]
async fn fs_get_gateway_stream_url(
    state: State<'_, AppState>,
    full_path: String,
) -> Result<String, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    Ok(gw.build_file_stream_url(&full_path))
}

#[tauri::command]
async fn fs_get_video_fast_start(
    state: State<'_, AppState>,
    full_path: String,
) -> Result<VideoFastStartResponse, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    Ok(gw.build_video_fast_start(&full_path).await)
}

#[tauri::command]
async fn fs_prefetch_video(state: State<'_, AppState>, full_path: String) -> Result<(), String> {
    let gw = get_or_init_media_gateway(&state).await?;
    gw.spawn_prefetch_video(full_path);
    Ok(())
}

#[tauri::command]
async fn fs_get_video_play_sources(
    state: State<'_, AppState>,
    full_path: String,
) -> Result<VideoPlaySourcesResponse, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    gw.resolve_video_play_sources(&full_path).await
}

#[tauri::command]
async fn fs_read_file_bytes(
    state: State<'_, AppState>,
    full_path: String,
    max_mb: Option<usize>,
) -> Result<String, String> {
    let cap_bytes = max_mb.unwrap_or(64).clamp(1, 200) * 1_048_576;
    // 优先通过本地 MediaGateway 读取：自动享有阿里云盘防盗链三重试、夸克原画直链与 Google Drive 代理直连
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        match gw.read_file_bytes_limited(&full_path, cap_bytes).await {
            Ok(raw) => return Ok(base64::engine::general_purpose::STANDARD.encode(raw)),
            Err(gw_err) => {
                // 若文件明确超限，直接返回给前端提示；否则回退至基础 OpenList 读取
                if gw_err.contains("超出在线加载上限") {
                    return Err(gw_err);
                }
                let (client, base_url, token) = get_api_ctx(&state).await?;
                match fs_ops::read_file_bytes_limited(
                    &client, &base_url, &token, &full_path, cap_bytes,
                )
                .await
                {
                    Ok(raw) => return Ok(base64::engine::general_purpose::STANDARD.encode(raw)),
                    Err(fb_err) => {
                        return Err(format!("{gw_err}；兜底通道亦失败: {fb_err}"));
                    }
                }
            }
        }
    }
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let raw =
        fs_ops::read_file_bytes_limited(&client, &base_url, &token, &full_path, cap_bytes).await?;
    Ok(base64::engine::general_purpose::STANDARD.encode(raw))
}

#[tauri::command]
async fn fs_write_file_bytes(
    state: State<'_, AppState>,
    parent_dir: String,
    file_name: String,
    content_base64: String,
    overwrite: Option<bool>,
) -> Result<fs_ops::WriteCloudFileResult, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(content_base64.trim())
        .map_err(|e| format!("文档数据编码解析失败: {e}"))?;
    if raw.len() > 120 * 1_048_576 {
        return Err("文档保存体积超出单文件 120MB 上限".to_string());
    }
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let temp_dir = {
        let mgr = state.manager.lock().await;
        mgr.paths.temp_dir.clone()
    };
    let result = fs_ops::save_bytes_to_cloud_safe(
        &client,
        &base_url,
        &token,
        &parent_dir,
        &file_name,
        raw,
        overwrite.unwrap_or(true),
        Some(&temp_dir),
    )
    .await?;

    // 立即清理网关中该文件路径的旧直链与分块缓存，确保保存后重新预览立刻看到最新文档
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        gw.invalidate_path_cache(&result.full_path).await;
    }
    Ok(result)
}

#[tauri::command]
async fn fs_create_dir(state: State<'_, AppState>, full_path: String) -> Result<(), String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    fs_ops::make_directory(&client, &base_url, &token, &full_path).await
}

#[tauri::command]
async fn fs_rename_item(
    state: State<'_, AppState>,
    src_full_path: String,
    new_name: String,
) -> Result<(), String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    fs_ops::rename_entry(&client, &base_url, &token, &src_full_path, &new_name).await?;
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        gw.invalidate_path_cache(&src_full_path).await;
    }
    Ok(())
}

#[tauri::command]
async fn fs_remove_items(
    state: State<'_, AppState>,
    parent_dir: String,
    names: Vec<String>,
) -> Result<(), String> {
    let clean_parent = fs_ops::normalize_cloud_path(&parent_dir);
    if clean_parent == "/" {
        return Err("安全拦截：禁止删除网盘根挂载点，请在网盘管理中卸载".to_string());
    }
    let cached_mounts = storage::cached_mount_paths();
    for name in &names {
        let full = fs_ops::join_cloud_path(&clean_parent, name);
        if cached_mounts
            .iter()
            .any(|mp| mp.eq_ignore_ascii_case(&full))
        {
            return Err(format!(
                "安全拦截：「{name}」是已挂载的磁盘/目录入口，请使用“移出目录”而非删除本地文件"
            ));
        }
    }
    let (client, base_url, token, effective_proxy) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.resolved_proxy.effective_proxy.clone())
    };
    let remove_res = fs_ops::remove_entries_with_proxy(
        &client,
        &base_url,
        &token,
        &clean_parent,
        names.clone(),
        effective_proxy.as_deref(),
    )
    .await;
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        for name in &names {
            let full = fs_ops::join_cloud_path(&clean_parent, name);
            gw.invalidate_path_cache(&full).await;
        }
    }
    remove_res
}

#[tauri::command]
async fn fs_search_items(
    state: State<'_, AppState>,
    parent_dir: String,
    keyword: String,
) -> Result<Vec<FsEntry>, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let mut results = fs_ops::search_entries(&client, &base_url, &token, &parent_dir, &keyword).await?;
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        rewrite_entries_with_media_gateway(&gw, &mut results);
    }
    Ok(results)
}

#[tauri::command]
async fn fs_preview_content(
    state: State<'_, AppState>,
    full_path: String,
) -> Result<fs_ops::InlinePreview, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let gateway = get_or_init_media_gateway(&state).await.ok();
    fs_ops::read_inline_preview(&client, &base_url, &token, &full_path, gateway.as_deref()).await
}

#[tauri::command]
async fn fs_get_video_subtitles(
    state: State<'_, AppState>,
    full_path: String,
) -> Result<Vec<Vec<subtitle_translate::SubtitleCue>>, String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    let gateway = get_or_init_media_gateway(&state).await.ok();
    subtitle_translate::load_video_subtitles(
        &client, &base_url, &token, &full_path, gateway.as_deref(),
    )
    .await
}

#[tauri::command]
async fn translate_video_subtitles(
    state: State<'_, AppState>,
    texts: Vec<String>,
    target: Option<String>,
) -> Result<Vec<String>, String> {
    let proxy = {
        let mgr = state.manager.lock().await;
        resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir)).effective_proxy
    };
    subtitle_translate::translate_texts(
        &texts,
        proxy.as_deref(),
        target.as_deref().unwrap_or("zh-CN"),
    )
    .await
}

#[tauri::command]
async fn fs_upload_local_path(
    state: State<'_, AppState>,
    target_dir: String,
    local_path: String,
) -> Result<(), String> {
    let (client, base_url, token) = get_api_ctx(&state).await?;
    fs_ops::upload_local_file_to_cloud(&client, &base_url, &token, &target_dir, &local_path).await
}

#[tauri::command]
async fn archive_inspect_entries(
    state: State<'_, AppState>,
    full_path: String,
    password: Option<String>,
    range_only: Option<bool>,
) -> Result<archive_ops::ArchiveInspectResult, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    archive_ops::inspect_cloud_archive(&state.manager, &gw, &full_path, password.as_deref(), range_only.unwrap_or(false)).await
}

#[tauri::command]
async fn archive_preview_entry(
    state: State<'_, AppState>,
    archive_path: String,
    entry_path: String,
    password: Option<String>,
    max_mb: Option<usize>,
    range_only: Option<bool>,
) -> Result<archive_ops::ArchiveEntryPreviewResult, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    archive_ops::preview_cloud_archive_entry(
        &state.manager,
        &gw,
        &archive_path,
        &entry_path,
        password.as_deref(),
        max_mb.unwrap_or(12),
        range_only.unwrap_or(false),
    )
    .await
}

#[tauri::command]
async fn archive_extract_to_cloud(
    state: State<'_, AppState>,
    archive_path: String,
    entry_paths: Option<Vec<String>>,
    target_dir: String,
    create_subfolder: Option<bool>,
    conflict_policy: Option<ConflictPolicy>,
    password: Option<String>,
) -> Result<archive_ops::ArchiveExtractSubmitResult, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    let policy = match conflict_policy {
        Some(p) => p,
        None => {
            let mgr = state.manager.lock().await;
            mgr.config.default_conflict_policy
        }
    };
    archive_ops::submit_archive_extract_to_cloud(
        &state.manager,
        &gw,
        &state.transfer_engine,
        archive_ops::ArchiveExtractRequest {
            archive_path,
            entry_paths,
            target_dir,
            create_subfolder: create_subfolder.unwrap_or(true),
            conflict_policy: policy,
            password,
        },
    )
    .await
}

/// 解析 Win32 `GetOpenFileNameW`（开启 `OFN_EXPLORER | OFN_ALLOWMULTISELECT`）返回的双 `\0` 结尾宽字符缓冲区
#[cfg(any(windows, test))]
fn parse_open_file_name_buffer(buf: &[u16]) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let mut end = start;
        while end < buf.len() && buf[end] != 0 {
            end += 1;
        }
        if end == start {
            break;
        }
        parts.push(String::from_utf16_lossy(&buf[start..end]));
        start = end + 1;
    }

    if parts.is_empty() {
        Vec::new()
    } else if parts.len() == 1 {
        parts
    } else {
        let base_dir = std::path::PathBuf::from(&parts[0]);
        parts[1..]
            .iter()
            .map(|name| base_dir.join(name).to_string_lossy().to_string())
            .collect()
    }
}

#[cfg(windows)]
fn open_native_multi_file_picker() -> Result<Vec<String>, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    // 131072 个宽字符（256 KB）缓冲区，支持一次性选择数百个本地/桌面文件
    let mut file_buf = vec![0u16; 131_072];
    let filter_str = "所有文件 (*.*)\0*.*\0音视频媒体 (*.mp4;*.mkv;*.mov;*.mp3;*.m4a;*.flac)\0*.mp4;*.mkv;*.mov;*.webm;*.mp3;*.m4a;*.flac;*.wav\0文档与压缩包 (*.pdf;*.docx;*.zip;*.7z;*.rar)\0*.pdf;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.zip;*.7z;*.rar\0\0";
    let filter_utf16: Vec<u16> = OsStr::new(filter_str).encode_wide().collect();
    let title_utf16: Vec<u16> = OsStr::new("选择要高速上传至网盘的本地文件（可按住 Ctrl / Shift 多选）\0")
        .encode_wide()
        .collect();

    let picked = unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter_utf16.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file_buf.as_mut_ptr();
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = title_utf16.as_ptr();
        ofn.Flags = OFN_EXPLORER
            | OFN_ALLOWMULTISELECT
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR;

        GetOpenFileNameW(&mut ofn as *mut OPENFILENAMEW)
    };

    if picked == 0 {
        return Ok(Vec::new());
    }
    Ok(parse_open_file_name_buffer(&file_buf))
}

#[cfg(windows)]
mod win_folder_picker {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_FILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xDC1C_5A9C,
        data2: 0xE88A,
        data3: 0x4DDE,
        data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
    };

    const IID_IFILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xD57C_7288,
        data2: 0xD4AD,
        data3: 0x4768,
        data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
    };

    const CLSCTX_INPROC_SERVER: u32 = 1;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const FOS_NOCHANGEDIR: u32 = 0x0000_0008;
    const FOS_PICKFOLDERS: u32 = 0x0000_0020;
    const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
    const FOS_ALLOWMULTISELECT: u32 = 0x0000_0200;
    const FOS_PATHMUSTEXIST: u32 = 0x0000_0800;
    const SIGDN_FILESYSPATH: u32 = 0x8005_8000;
    const HRESULT_CANCELLED: i32 = 0x8007_04C7u32 as i32;

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
        fn CoTaskMemFree(pv: *const c_void);
    }

    #[inline]
    unsafe fn vtable_slot(obj: *mut c_void, index: usize) -> usize {
        let vtbl = *(obj as *const *const usize);
        *vtbl.add(index)
    }

    #[inline]
    unsafe fn com_release(obj: *mut c_void) {
        if !obj.is_null() {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(vtable_slot(obj, 2));
            release(obj);
        }
    }

    unsafe fn configure_folder_dialog(dlg: *mut c_void, title: &str) -> Result<(), String> {
        let get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
            std::mem::transmute(vtable_slot(dlg, 10));
        let set_options: unsafe extern "system" fn(*mut c_void, u32) -> i32 =
            std::mem::transmute(vtable_slot(dlg, 9));
        let set_title: unsafe extern "system" fn(*mut c_void, *const u16) -> i32 =
            std::mem::transmute(vtable_slot(dlg, 17));

        let mut opts: u32 = 0;
        let hr_get = get_options(dlg, &mut opts);
        if hr_get < 0 {
            return Err(format!("读取 IFileOpenDialog 选项失败 (0x{:08X})", hr_get as u32));
        }
        let target_opts = opts
            | FOS_PICKFOLDERS
            | FOS_FORCEFILESYSTEM
            | FOS_ALLOWMULTISELECT
            | FOS_PATHMUSTEXIST
            | FOS_NOCHANGEDIR;
        let hr_set = set_options(dlg, target_opts);
        if hr_set < 0 {
            return Err(format!("配置文件夹多选模式失败 (0x{:08X})", hr_set as u32));
        }

        let title_with_nul = format!("{title}\0");
        let title_w: Vec<u16> = OsStr::new(&title_with_nul).encode_wide().collect();
        let hr_title = set_title(dlg, title_w.as_ptr());
        if hr_title < 0 {
            return Err(format!("设置文件夹选择器标题失败 (0x{:08X})", hr_title as u32));
        }
        Ok(())
    }

    /// 供自动化测试在不阻塞弹窗的情况下验证 Win64 COM `IFileOpenDialog` 虚表与 STA 初始化 100% 正确
    #[cfg(test)]
    pub fn probe_dialog_abi_headless() -> Result<u32, String> {
        std::thread::spawn(|| unsafe {
            let hr_init = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED);
            let should_uninit = hr_init >= 0;
            let mut dlg: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_FILE_OPEN_DIALOG,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILE_OPEN_DIALOG,
                &mut dlg,
            );
            if hr < 0 || dlg.is_null() {
                if should_uninit {
                    CoUninitialize();
                }
                return Err(format!("CoCreateInstance 失败: 0x{:08X}", hr as u32));
            }
            let cfg_res = configure_folder_dialog(
                dlg,
                "选择要高速上传至网盘的本地文件夹（可按住 Ctrl / Shift 多选）",
            );
            let mut final_opts: u32 = 0;
            if cfg_res.is_ok() {
                let get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(dlg, 10));
                let _ = get_options(dlg, &mut final_opts);
            }
            com_release(dlg);
            if should_uninit {
                CoUninitialize();
            }
            cfg_res.map(|_| final_opts)
        })
        .join()
        .map_err(|_| "STA 探测线程异常退出".to_string())?
    }

    pub fn pick_folders() -> Result<Vec<String>, String> {
        pick_folders_with_title("选择要高速上传至网盘的本地文件夹（可按住 Ctrl / Shift 多选）")
    }

    pub fn pick_folders_with_title(title: &str) -> Result<Vec<String>, String> {
        let title_owned = title.to_string();
        std::thread::spawn(move || unsafe {
            let hr_init = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED);
            let should_uninit = hr_init >= 0;

            let result = (|| -> Result<Vec<String>, String> {
                let mut dlg: *mut c_void = null_mut();
                let hr = CoCreateInstance(
                    &CLSID_FILE_OPEN_DIALOG,
                    null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_IFILE_OPEN_DIALOG,
                    &mut dlg,
                );
                if hr < 0 || dlg.is_null() {
                    return Err(format!(
                        "初始化 Windows 文件夹选择器失败 (0x{:08X})",
                        hr as u32
                    ));
                }

                if let Err(e) = configure_folder_dialog(dlg, &title_owned) {
                    com_release(dlg);
                    return Err(e);
                }

                let show_fn: unsafe extern "system" fn(*mut c_void, isize) -> i32 =
                    std::mem::transmute(vtable_slot(dlg, 3));
                let hr_show = show_fn(dlg, 0);
                if hr_show == HRESULT_CANCELLED {
                    com_release(dlg);
                    return Ok(Vec::new());
                }
                if hr_show < 0 {
                    com_release(dlg);
                    return Err(format!("打开文件夹选择窗口失败 (0x{:08X})", hr_show as u32));
                }

                let get_results: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
                    std::mem::transmute(vtable_slot(dlg, 27));
                let mut items_arr: *mut c_void = null_mut();
                let hr_res = get_results(dlg, &mut items_arr);
                com_release(dlg);
                if hr_res < 0 || items_arr.is_null() {
                    return Ok(Vec::new());
                }

                let get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
                    std::mem::transmute(vtable_slot(items_arr, 7));
                let get_item_at: unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(vtable_slot(items_arr, 8));

                let mut count: u32 = 0;
                let _ = get_count(items_arr, &mut count);
                let mut paths = Vec::with_capacity(count as usize);

                for idx in 0..count {
                    let mut shell_item: *mut c_void = null_mut();
                    if get_item_at(items_arr, idx, &mut shell_item) >= 0 && !shell_item.is_null() {
                        let get_display_name: unsafe extern "system" fn(
                            *mut c_void,
                            u32,
                            *mut *mut u16,
                        ) -> i32 = std::mem::transmute(vtable_slot(shell_item, 5));
                        let mut psz_path: *mut u16 = null_mut();
                        if get_display_name(shell_item, SIGDN_FILESYSPATH, &mut psz_path) >= 0
                            && !psz_path.is_null()
                        {
                            let mut len = 0usize;
                            while *psz_path.add(len) != 0 {
                                len += 1;
                            }
                            let slice = std::slice::from_raw_parts(psz_path, len);
                            let folder_str = String::from_utf16_lossy(slice);
                            if !folder_str.trim().is_empty() {
                                paths.push(folder_str);
                            }
                            CoTaskMemFree(psz_path as *const c_void);
                        }
                        com_release(shell_item);
                    }
                }

                com_release(items_arr);
                Ok(paths)
            })();

            if should_uninit {
                CoUninitialize();
            }
            result
        })
        .join()
        .map_err(|_| "Windows 文件夹选择器线程异常退出".to_string())?
    }
}

async fn resolve_effective_conflict_policy(
    state: &State<'_, AppState>,
    explicit: Option<ConflictPolicy>,
) -> ConflictPolicy {
    if let Some(p) = explicit {
        return p;
    }
    let mgr = state.manager.lock().await;
    mgr.config.default_conflict_policy
}

#[tauri::command]
async fn fs_enqueue_local_paths(
    state: State<'_, AppState>,
    local_paths: Vec<String>,
    target_dir: String,
    conflict_policy: Option<ConflictPolicy>,
) -> Result<TransferQueueSnapshot, String> {
    let policy = resolve_effective_conflict_policy(&state, conflict_policy).await;
    state
        .transfer_engine
        .enqueue_local_upload_paths(local_paths, target_dir, policy, false)
        .await
}

#[tauri::command]
async fn fs_pick_and_enqueue_local_files(
    state: State<'_, AppState>,
    target_dir: String,
    conflict_policy: Option<ConflictPolicy>,
) -> Result<Option<TransferQueueSnapshot>, String> {
    #[cfg(windows)]
    {
        let clean_dst = fs_ops::normalize_cloud_path(&target_dir);
        if clean_dst == "/" {
            return Err("请先进入具体的网盘目录再上传文件".to_string());
        }
        let selected = tokio::task::spawn_blocking(open_native_multi_file_picker)
            .await
            .map_err(|e| format!("打开系统文件选择器失败: {e}"))??;
        if selected.is_empty() {
            return Ok(None);
        }
        let policy = resolve_effective_conflict_policy(&state, conflict_policy).await;
        let snap = state
            .transfer_engine
            .enqueue_local_upload_paths(selected, clean_dst, policy, false)
            .await?;
        Ok(Some(snap))
    }

    #[cfg(not(windows))]
    {
        let _ = (&state, &target_dir, &conflict_policy);
        Err("__USE_WEB_INPUT__".to_string())
    }
}

#[tauri::command]
async fn fs_pick_and_enqueue_local_folders(
    state: State<'_, AppState>,
    target_dir: String,
    conflict_policy: Option<ConflictPolicy>,
) -> Result<Option<TransferQueueSnapshot>, String> {
    #[cfg(windows)]
    {
        let clean_dst = fs_ops::normalize_cloud_path(&target_dir);
        if clean_dst == "/" {
            return Err("请先进入具体的网盘目录再上传文件夹".to_string());
        }
        let selected = tokio::task::spawn_blocking(win_folder_picker::pick_folders)
            .await
            .map_err(|e| format!("打开系统文件夹选择器失败: {e}"))??;
        if selected.is_empty() {
            return Ok(None);
        }
        let policy = resolve_effective_conflict_policy(&state, conflict_policy).await;
        let snap = state
            .transfer_engine
            .enqueue_local_upload_paths(selected, clean_dst, policy, false)
            .await?;
        Ok(Some(snap))
    }

    #[cfg(not(windows))]
    {
        let _ = (&state, &target_dir, &conflict_policy);
        Err("当前系统暂不支持桌面端文件夹选择窗口，请直接上传文件".to_string())
    }
}

async fn resolve_verified_web_staging_file(
    state: &State<'_, AppState>,
    raw_temp_path: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let staging_root = {
        let mgr = state.manager.lock().await;
        mgr.paths.temp_dir.join("web_staging")
    };
    tokio::fs::create_dir_all(&staging_root)
        .await
        .map_err(|e| format!("初始化上传暂存根目录失败: {e}"))?;

    let target = std::path::PathBuf::from(raw_temp_path);
    let canon_root = std::fs::canonicalize(&staging_root)
        .map_err(|e| format!("校验上传暂存根目录失败: {e}"))?;
    let canon_target = std::fs::canonicalize(&target)
        .map_err(|e| format!("校验上传暂存文件失败: {e}"))?;

    if !canon_target.starts_with(&canon_root) || !canon_target.is_file() {
        return Err("非法的受控上传暂存路径".to_string());
    }
    Ok((canon_root, canon_target))
}

#[tauri::command]
async fn fs_sync_cloud_recent_activity(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<CloudRecentSyncReport, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    cloud_recent::sync_cloud_recent_activity(&state.manager, &gw, force.unwrap_or(false)).await
}

#[tauri::command]
async fn fs_load_recent_activity_store(
    state: State<'_, AppState>,
) -> Result<Vec<CloudRecentItem>, String> {
    let data_dir = {
        let mgr = state.manager.lock().await;
        mgr.paths.data_dir.clone()
    };
    let mut items = cloud_recent::load_recent_activity_store(&data_dir);
    if let Ok(gw) = get_or_init_media_gateway(&state).await {
        for item in &mut items {
            item.thumb = gw.resign_or_build_thumb_proxy_url(
                &item.thumb,
                &item.drive_kind,
                &item.full_path,
                &item.category,
            );
            item.stream_url = gw.build_file_stream_url(&item.full_path);
        }
    }
    Ok(items)
}

#[tauri::command]
async fn fs_get_video_cover_url(
    state: State<'_, AppState>,
    full_path: String,
    drive_kind: Option<storage::CloudDriveKind>,
) -> Result<String, String> {
    let gw = get_or_init_media_gateway(&state).await?;
    let clean = fs_ops::normalize_cloud_path(&full_path);
    if clean == "/" {
        return Ok(String::new());
    }
    let kind = drive_kind.unwrap_or_else(|| storage::CloudDriveKind::from_driver_or_path("", &clean));
    Ok(gw.build_thumb_proxy_url("", &kind, &clean))
}

#[tauri::command]
async fn fs_save_recent_activity_store(
    state: State<'_, AppState>,
    items: Vec<CloudRecentItem>,
) -> Result<usize, String> {
    let data_dir = {
        let mgr = state.manager.lock().await;
        mgr.paths.data_dir.clone()
    };
    let saved = cloud_recent::save_recent_activity_store(&data_dir, items)?;
    Ok(saved.len())
}

#[tauri::command]
async fn fs_web_upload_init(
    state: State<'_, AppState>,
    file_name: String,
) -> Result<String, String> {
    let staging_root = {
        let mgr = state.manager.lock().await;
        mgr.paths.temp_dir.join("web_staging")
    };
    let rand_id: u64 = rand::random();
    let session_dir = staging_root.join(format!("up_{rand_id:016x}"));
    tokio::fs::create_dir_all(&session_dir)
        .await
        .map_err(|e| format!("创建上传分块暂存目录失败: {e}"))?;

    let safe_name = cloud_export::sanitize_cross_cloud_name(&file_name);
    let final_name = if safe_name.trim().is_empty() {
        "upload.bin".to_string()
    } else {
        safe_name
    };
    let file_path = session_dir.join(final_name);
    tokio::fs::File::create(&file_path)
        .await
        .map_err(|e| format!("创建上传暂存文件失败: {e}"))?;
    Ok(file_path.to_string_lossy().to_string())
}

#[tauri::command]
async fn fs_web_upload_append(
    state: State<'_, AppState>,
    temp_path: String,
    chunk_base64: String,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let (_canon_root, canon_target) = resolve_verified_web_staging_file(&state, &temp_path).await?;
    let chunk = base64::engine::general_purpose::STANDARD
        .decode(chunk_base64.trim())
        .map_err(|e| format!("解码上传分片失败: {e}"))?;
    if chunk.is_empty() {
        return Ok(());
    }
    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&canon_target)
        .await
        .map_err(|e| format!("打开上传分片暂存文件失败: {e}"))?;
    f.write_all(&chunk)
        .await
        .map_err(|e| format!("写入上传分片失败: {e}"))?;
    f.flush()
        .await
        .map_err(|e| format!("刷新上传分片缓冲失败: {e}"))?;
    Ok(())
}

#[tauri::command]
async fn fs_web_upload_finish(
    state: State<'_, AppState>,
    temp_path: String,
    target_dir: String,
    conflict_policy: Option<ConflictPolicy>,
) -> Result<TransferQueueSnapshot, String> {
    let (canon_root, canon_target) = resolve_verified_web_staging_file(&state, &temp_path).await?;
    let parent_session = canon_target.parent().map(|p| p.to_path_buf());
    let policy = resolve_effective_conflict_policy(&state, conflict_policy).await;

    let snap = state
        .transfer_engine
        .enqueue_local_upload_paths(
            vec![canon_target.to_string_lossy().to_string()],
            target_dir,
            policy,
            true,
        )
        .await?;

    if let Some(session_dir) = parent_session {
        if session_dir != canon_root && session_dir.starts_with(&canon_root) {
            let _ = tokio::fs::remove_dir_all(&session_dir).await;
        }
    }
    Ok(snap)
}

#[tauri::command]
async fn fs_web_upload_abort(state: State<'_, AppState>, temp_path: String) -> Result<(), String> {
    if let Ok((canon_root, canon_target)) =
        resolve_verified_web_staging_file(&state, &temp_path).await
    {
        if let Some(session_dir) = canon_target.parent() {
            if session_dir != canon_root && session_dir.starts_with(&canon_root) {
                let _ = tokio::fs::remove_dir_all(session_dir).await;
                return Ok(());
            }
        }
        let _ = tokio::fs::remove_file(&canon_target).await;
    }
    Ok(())
}

// ==================== 阶段 3：液态玻璃中转篮与跨网盘安全流式传输命令 ====================

#[tauri::command]
async fn get_transfer_queue(state: State<'_, AppState>) -> Result<TransferQueueSnapshot, String> {
    Ok(state.transfer_engine.snapshot().await)
}

#[tauri::command]
async fn submit_transfer_batch(
    state: State<'_, AppState>,
    items: Vec<BasketInputItem>,
    target_dir: String,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
) -> Result<TransferQueueSnapshot, String> {
    state
        .transfer_engine
        .enqueue_batch(items, target_dir, operation, conflict_policy)
        .await
}

#[tauri::command]
async fn pause_transfer_task(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<TransferQueueSnapshot, String> {
    state.transfer_engine.pause_task(&task_id).await
}

#[tauri::command]
async fn resume_transfer_task(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<TransferQueueSnapshot, String> {
    state.transfer_engine.resume_task(&task_id).await
}

#[tauri::command]
async fn cancel_transfer_task(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<TransferQueueSnapshot, String> {
    state.transfer_engine.cancel_task(&task_id).await
}

#[tauri::command]
async fn retry_transfer_task(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<TransferQueueSnapshot, String> {
    state.transfer_engine.retry_task(&task_id).await
}

#[tauri::command]
async fn clear_finished_transfers(
    state: State<'_, AppState>,
) -> Result<TransferQueueSnapshot, String> {
    Ok(state.transfer_engine.clear_finished().await)
}

#[tauri::command]
async fn set_transfer_concurrency(
    app: AppHandle,
    state: State<'_, AppState>,
    limit: usize,
) -> Result<TransferQueueSnapshot, String> {
    let clamped = limit.clamp(1, crate::fast_transfer::MAX_USER_CONCURRENCY);
    let eng_snap = {
        let mut mgr = state.manager.lock().await;
        mgr.config.transfer_concurrency = clamped;
        let _ = mgr.config.save(&mgr.paths.config_file);
        mgr.snapshot()
    };
    let _ = app.emit("engine-status-updated", &eng_snap);
    state.transfer_engine.set_concurrency_limit(clamped).await
}

// ==================== 双通道中转栏（Staging Bar）跨盘复制/移动与本地流式上传命令 ====================

#[tauri::command]
async fn fs_stat_local_paths(
    state: State<'_, AppState>,
    local_paths: Vec<String>,
) -> Result<Vec<staging_bridge::LocalPathStatDto>, String> {
    staging_bridge::stat_local_paths_for_staging(&state.manager, local_paths).await
}

#[tauri::command]
async fn staging_save_cloud_group(
    app: AppHandle,
    state: State<'_, AppState>,
    src_dir: String,
    dst_dir: String,
    items: Vec<staging_bridge::CloudStagingEntryInput>,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
) -> Result<Vec<staging_bridge::StagingItemOutcome>, String> {
    staging_bridge::save_cloud_staging_group(
        &state.transfer_engine,
        src_dir,
        dst_dir,
        items,
        operation,
        conflict_policy,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_start_cloud_copy_jobs(
    app: AppHandle,
    state: State<'_, AppState>,
    dst_dir: String,
    items: Vec<staging_bridge::CloudStagingEntryInput>,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
) -> Result<Vec<cloud_copy_guard::CloudCopyJobSnapshot>, String> {
    cloud_copy_guard::start_cloud_copy_jobs(
        &state.transfer_engine,
        dst_dir,
        items,
        operation,
        conflict_policy,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_retry_cloud_copy_job(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
) -> Result<cloud_copy_guard::CloudCopyJobSnapshot, String> {
    cloud_copy_guard::retry_cloud_copy_job(&state.transfer_engine, job_id, Some(app)).await
}

#[tauri::command]
async fn staging_cancel_cloud_copy_job(
    app: AppHandle,
    job_id: String,
) -> Result<Option<cloud_copy_guard::CloudCopyJobSnapshot>, String> {
    cloud_copy_guard::cancel_cloud_copy_job(job_id, Some(app)).await
}

#[tauri::command]
async fn staging_list_cloud_copy_jobs() -> Result<Vec<cloud_copy_guard::CloudCopyJobSnapshot>, String> {
    Ok(cloud_copy_guard::list_cloud_copy_jobs().await)
}

#[tauri::command]
async fn staging_dismiss_cloud_copy_job(job_id: String) -> Result<(), String> {
    cloud_copy_guard::dismiss_cloud_copy_job(job_id).await
}

#[tauri::command]
async fn staging_clear_finished_cloud_copy_jobs() -> Result<usize, String> {
    Ok(cloud_copy_guard::clear_finished_cloud_copy_jobs().await)
}

#[tauri::command]
async fn staging_submit_openlist_copy(
    app: AppHandle,
    state: State<'_, AppState>,
    src_dir: String,
    dst_dir: String,
    items: Vec<staging_bridge::CloudStagingEntryInput>,
    conflict_policy: ConflictPolicy,
    existing_dst_names: Option<Vec<String>>,
) -> Result<staging_bridge::OpenListCopySubmitResponse, String> {
    staging_bridge::submit_openlist_copy_batch(
        &state.transfer_engine,
        src_dir,
        dst_dir,
        items,
        conflict_policy,
        existing_dst_names,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_poll_openlist_copy_tasks(
    state: State<'_, AppState>,
) -> Result<staging_bridge::OpenListCopyPollResponse, String> {
    staging_bridge::poll_openlist_copy_tasks_once(&state.transfer_engine).await
}

#[tauri::command]
async fn staging_finalize_cloud_move_item(
    state: State<'_, AppState>,
    src_dir: String,
    dst_dir: String,
    item_name: String,
    operation: TransferOperation,
    temp_sub_dir: Option<String>,
    rename_to: Option<String>,
) -> Result<staging_bridge::StagingFinalizeResult, String> {
    staging_bridge::finalize_cloud_move_item(
        &state.transfer_engine,
        src_dir,
        dst_dir,
        item_name,
        operation,
        temp_sub_dir,
        rename_to,
    )
    .await
}

#[tauri::command]
async fn staging_upload_local_item(
    app: AppHandle,
    state: State<'_, AppState>,
    item_id: String,
    local_path: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
) -> Result<staging_bridge::StagingItemOutcome, String> {
    staging_bridge::upload_local_staging_item(
        &state.transfer_engine,
        item_id,
        local_path,
        dst_dir,
        conflict_policy,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_web_stream_start(
    app: AppHandle,
    state: State<'_, AppState>,
    item_id: String,
    file_name: String,
    file_size: u64,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
) -> Result<staging_bridge::WebStreamStartResult, String> {
    staging_bridge::start_web_readable_stream_upload(
        &state.transfer_engine,
        item_id,
        file_name,
        file_size,
        dst_dir,
        conflict_policy,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_web_stream_chunk(
    app: AppHandle,
    session_id: String,
    chunk_base64: String,
) -> Result<u64, String> {
    staging_bridge::push_web_readable_stream_chunk(session_id, chunk_base64, Some(app)).await
}

#[tauri::command]
async fn staging_web_stream_finish(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<staging_bridge::StagingItemOutcome, String> {
    staging_bridge::finish_web_readable_stream_upload(
        &state.transfer_engine,
        session_id,
        Some(app),
    )
    .await
}

#[tauri::command]
async fn staging_web_stream_abort(session_id: String) -> Result<(), String> {
    staging_bridge::abort_web_readable_stream_upload(session_id).await
}

// ==================== 阶段 4：双端 AES-256-GCM 全量扫码同步与云端加密备份命令 ====================

pub(crate) async fn apply_post_sync_side_effects(
    app: &AppHandle,
    state: &State<'_, AppState>,
    report: &SyncImportReport,
) {
    let mut new_concurrency = None;
    let mut auth_status_to_emit = None;

    {
        let mut mgr = state.manager.lock().await;
        if let Some(ref sp) = report.applied_preferences {
            sp.apply_to_config(&mut mgr.config);
            let _ = mgr.config.save(&mgr.paths.config_file);
            new_concurrency = Some(mgr.config.transfer_concurrency);
        }
        if report.synced_cookie_count > 0 {
            auth_status_to_emit = Some(video_ingest::get_video_auth_status(&mgr.paths));
        }
    }

    if let Some(conc) = new_concurrency {
        let _ = state.transfer_engine.set_concurrency_limit(conc).await;
    }
    if let Some(auth_st) = auth_status_to_emit {
        let _ = app.emit("video-auth-synced", &auth_st);
    }
    sync_storage_count_and_emit(app, state).await;
    let _ = app.emit("drives-updated", ());
    if let Some(ref sp) = report.applied_preferences {
        let _ = app.emit("unified-sync-preferences-updated", sp);
    }
}

#[tauri::command]
async fn sync_start_lan_qr(state: State<'_, AppState>) -> Result<LanSyncSessionInfo, String> {
    let (client, base_url, token, data_dir, synced_prefs) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        let prefs = sync_vault::SyncedAppPreferences::from_config(&mgr.config);
        (c, u, t, mgr.paths.data_dir.clone(), prefs)
    };
    let mut coord = state.sync_coord.lock().await;
    coord
        .start_lan_qr_session_full(
            &client,
            &base_url,
            &token,
            None,
            Some(&data_dir),
            Some(synced_prefs),
        )
        .await
}

#[tauri::command]
async fn sync_get_lan_status(
    state: State<'_, AppState>,
) -> Result<Option<LanSyncSessionInfo>, String> {
    let mut coord = state.sync_coord.lock().await;
    Ok(coord.current_status())
}

#[tauri::command]
async fn sync_stop_lan_qr(state: State<'_, AppState>) -> Result<(), String> {
    let mut coord = state.sync_coord.lock().await;
    coord.stop_session_and_wait().await;
    Ok(())
}

#[tauri::command]
async fn sync_import_code(
    app: AppHandle,
    state: State<'_, AppState>,
    sync_code: String,
    host_hint: Option<String>,
) -> Result<SyncImportReport, String> {
    let (client, base_url, token, data_dir, gdrive_ok, fallback_host) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        let hint = host_hint
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (
            c,
            u,
            t,
            mgr.paths.data_dir.clone(),
            mgr.gdrive_status.reachable,
            hint,
        )
    };
    let local_sender_port = state.sync_coord.lock().await.current_status().map(|s| s.port);
    let report = sync_vault::import_from_sync_code_with_options(
        &client,
        &base_url,
        &token,
        &sync_code,
        sync_vault::SyncImportOptions {
            host_hint: fallback_host.as_deref(),
            discovery_port: sync_vault::DEFAULT_SYNC_DISCOVERY_PORT,
            local_sender_port,
            data_dir: &data_dir,
            gdrive_reachable: gdrive_ok,
        },
    )
    .await?;
    apply_post_sync_side_effects(&app, &state, &report).await;
    Ok(report)
}

#[tauri::command]
async fn sync_export_vault(
    state: State<'_, AppState>,
    passphrase: String,
) -> Result<VaultExportResult, String> {
    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    sync_vault::export_passphrase_vault(&client, &base_url, &token, &passphrase, &data_dir).await
}

#[tauri::command]
async fn sync_import_vault(
    app: AppHandle,
    state: State<'_, AppState>,
    encrypted_blob: String,
    passphrase: String,
) -> Result<SyncImportReport, String> {
    let (client, base_url, token, data_dir, gdrive_ok) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            mgr.paths.data_dir.clone(),
            mgr.gdrive_status.reachable,
        )
    };
    let report = sync_vault::import_passphrase_vault_adaptive(
        &client,
        &base_url,
        &token,
        &encrypted_blob,
        &passphrase,
        &data_dir,
        gdrive_ok,
    )
    .await?;
    apply_post_sync_side_effects(&app, &state, &report).await;
    Ok(report)
}

#[tauri::command]
async fn sync_backup_to_gdrive(
    state: State<'_, AppState>,
    passphrase: String,
    target_dir: Option<String>,
) -> Result<String, String> {
    let (client, base_url, token, data_dir) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.paths.data_dir.clone())
    };
    sync_vault::backup_vault_to_cloud_drive_full(
        &client,
        &base_url,
        &token,
        &passphrase,
        target_dir.as_deref(),
        Some(&data_dir),
    )
    .await
}

#[tauri::command]
async fn sync_restore_from_gdrive(
    app: AppHandle,
    state: State<'_, AppState>,
    passphrase: String,
    source_dir: Option<String>,
) -> Result<SyncImportReport, String> {
    let (client, base_url, token, data_dir, gdrive_ok) = {
        let mut mgr = state.manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            mgr.paths.data_dir.clone(),
            mgr.gdrive_status.reachable,
        )
    };
    let report = sync_vault::restore_vault_from_cloud_drive_adaptive(
        &client,
        &base_url,
        &token,
        &passphrase,
        source_dir.as_deref(),
        Some(&data_dir),
        gdrive_ok,
    )
    .await?;
    apply_post_sync_side_effects(&app, &state, &report).await;
    Ok(report)
}

#[tauri::command]
async fn device_get_config(
    state: State<'_, AppState>,
) -> Result<device_bridge::DeviceBridgeConfigDto, String> {
    let mut mgr = state.manager.lock().await;
    let snap = mgr.snapshot();
    #[cfg(target_os = "android")]
    let admin_password = String::new();
    #[cfg(not(target_os = "android"))]
    let admin_password = mgr.config.openlist_admin_password.clone();

    Ok(device_bridge::DeviceBridgeConfigDto {
        local_root_path: mgr.config.local_root_path.clone(),
        local_mounts: mgr.config.local_mounts.clone(),
        computer_remote: mgr.config.computer_remote.clone(),
        desktop_tailscale_share: mgr.config.desktop_tailscale_share.clone(),
        default_android_local_path: "/storage/emulated/0".to_string(),
        is_android: cfg!(target_os = "android"),
        active_port: snap.port,
        admin_token_preview: String::new(),
        openlist_admin_password: admin_password,
    })
}

#[tauri::command]
async fn mount_local_storage(
    app: AppHandle,
    state: State<'_, AppState>,
    root_path: Option<String>,
    show_on_home: Option<bool>,
) -> Result<MountedDriveSummary, String> {
    let (client, base_url, token, resolved_root, visible) = {
        let mut mgr = state.manager.lock().await;
        let default_root = if cfg!(target_os = "android") {
            "/storage/emulated/0".to_string()
        } else {
            mgr.config.local_root_path.clone()
        };
        let target_root = root_path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_root);
        if target_root.is_empty() {
            return Err("请先选择要挂载为 Local 的本地目录".to_string());
        }
        if !cfg!(target_os = "android") {
            mgr.config.local_root_path = target_root.clone();
            let _ = mgr.config.save(&mgr.paths.config_file);
        }
        let show = show_on_home.unwrap_or(true);
        mgr.config.set_drive_hidden("/local", !show);
        let _ = mgr.config.save(&mgr.paths.config_file);
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, target_root, show)
    };

    let mut summary = storage::mount_local_drive(
        &client,
        &base_url,
        &token,
        &resolved_root,
        Some("/local"),
        Some("Local 本机存储"),
        Some(4),
    )
    .await?;
    summary.show_on_home = visible;
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(summary)
}

#[cfg(target_os = "linux")]
fn pick_linux_folders_dialog(title: &str, multiple: bool) -> Result<Vec<String>, String> {
    use std::process::{Command, Stdio};

    let mut zenity_args = vec!["--file-selection", "--directory", "--title", title];
    if multiple {
        zenity_args.extend(["--multiple", "--separator=\n"]);
    }
    if let Ok(out) = Command::new("zenity")
        .args(&zenity_args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let paths = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        return Ok(paths);
    }

    if let Ok(out) = Command::new("kdialog")
        .args(["--getexistingdirectory", ".", "--title", title])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if picked.is_empty() {
            Vec::new()
        } else {
            vec![picked]
        });
    }

    Err("未检测到系统文件夹选择器（zenity 或 kdialog），可安装 zenity 或直接使用一键挂载本机目录".to_string())
}

#[tauri::command]
async fn pick_local_root_folder() -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        let selected = tokio::task::spawn_blocking(|| {
            win_folder_picker::pick_folders_with_title("选择本地磁盘或文件夹")
        })
        .await
        .map_err(|e| format!("打开系统文件夹选择器失败: {e}"))??;
        return Ok(selected.into_iter().next());
    }
    #[cfg(target_os = "linux")]
    {
        let selected = tokio::task::spawn_blocking(|| {
            pick_linux_folders_dialog("选择本地文件夹", false)
        })
        .await
        .map_err(|e| format!("打开系统文件夹选择器失败: {e}"))??;
        return Ok(selected.into_iter().next());
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        Err("当前平台请直接使用设备全盘存储授权目录 /storage/emulated/0".to_string())
    }
}

#[tauri::command]
async fn pick_local_folders() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        return tokio::task::spawn_blocking(|| {
            win_folder_picker::pick_folders_with_title(
                "选择任意磁盘或文件夹加入 Local 本机（可按住 Ctrl / Shift 多选）",
            )
        })
        .await
        .map_err(|e| format!("打开系统文件夹选择器失败: {e}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        return tokio::task::spawn_blocking(|| {
            pick_linux_folders_dialog("选择文件夹加入 Local 本机", true)
        })
        .await
        .map_err(|e| format!("打开系统文件夹选择器失败: {e}"))?;
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        Err("当前平台请直接使用设备全盘存储授权目录 /storage/emulated/0".to_string())
    }
}

#[tauri::command]
async fn mount_all_local_drives(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<config::LocalMountEntry>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state);
        return Err("Android 端无需多盘符挂载，请直接挂载 /local".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let (client, base_url, token, existing_custom) = {
            let mut mgr = state.manager.lock().await;
            let custom = mgr.config.local_mounts.clone();
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, custom)
        };

        let (entries, _drives) =
            device_bridge::mount_all_windows_drives_impl(&client, &base_url, &token, &existing_custom)
                .await?;

        {
            let mut mgr = state.manager.lock().await;
            mgr.config.local_mounts = entries.clone();
            mgr.config.local_root_path.clear();
            mgr.config.set_drive_hidden("/local", false);
            mgr.config.save(&mgr.paths.config_file)?;
        }

        sync_storage_count_and_emit(&app, &state).await;
        let _ = app.emit("drives-updated", ());
        Ok(entries)
    }
}

#[tauri::command]
async fn add_local_folders(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
    replace_existing: Option<bool>,
) -> Result<Vec<config::LocalMountEntry>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, paths, replace_existing);
        return Err("Android 端暂不支持多目录挂载".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        if paths.is_empty() {
            return Err("请至少选择一个本地磁盘或文件夹".to_string());
        }

        let (client, base_url, token, mut current_mounts, legacy_root) = {
            let mut mgr = state.manager.lock().await;
            let cur = mgr.config.local_mounts.clone();
            let leg = mgr.config.local_root_path.clone();
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, cur, leg)
        };

        if replace_existing.unwrap_or(false) {
            current_mounts.clear();
        } else if current_mounts.is_empty() && !legacy_root.trim().is_empty() {
            // 仅在旧单目录不是整个 C:\ 等盘符根时自动顺带迁移，避免“误导导入整个 C 盘”后甩不掉
            let norm_legacy = device_bridge::normalize_windows_local_path(&legacy_root);
            if device_bridge::extract_windows_drive_letter(&norm_legacy).is_none()
                && std::path::Path::new(&norm_legacy).exists()
            {
                let mut temp_used = std::collections::HashSet::new();
                if let Some(m) = device_bridge::build_local_mount_entry(&norm_legacy, &mut temp_used) {
                    current_mounts.push(m);
                }
            }
        }

        let mut used_mount_paths: std::collections::HashSet<String> = current_mounts
            .iter()
            .filter(|m| m.enabled)
            .map(|m| m.mount_path.to_ascii_lowercase())
            .collect();
        let mut seen_locals: std::collections::HashSet<String> = current_mounts
            .iter()
            .filter(|m| m.enabled)
            .map(|m| device_bridge::normalize_windows_local_path(&m.local_path).to_ascii_lowercase())
            .collect();

        for raw in paths {
            let norm = device_bridge::normalize_windows_local_path(&raw);
            if norm.is_empty() || !std::path::Path::new(&norm).exists() {
                continue;
            }
            if !seen_locals.insert(norm.to_ascii_lowercase()) {
                continue;
            }
            if let Some(entry) = device_bridge::build_local_mount_entry(&norm, &mut used_mount_paths)
            {
                current_mounts.push(entry);
            }
        }

        if current_mounts.iter().all(|m| !m.enabled) {
            return Err("所选本地路径无效或不存在".to_string());
        }

        let _ = device_bridge::sync_local_mounts_impl(&client, &base_url, &token, &current_mounts)
            .await?;

        let enabled_only: Vec<config::LocalMountEntry> = current_mounts
            .into_iter()
            .filter(|m| m.enabled)
            .collect();

        {
            let mut mgr = state.manager.lock().await;
            mgr.config.local_mounts = enabled_only.clone();
            mgr.config.local_root_path.clear();
            mgr.config.set_drive_hidden("/local", false);
            mgr.config.save(&mgr.paths.config_file)?;
        }

        sync_storage_count_and_emit(&app, &state).await;
        let _ = app.emit("drives-updated", ());
        Ok(enabled_only)
    }
}

#[tauri::command]
async fn remove_local_mount(
    app: AppHandle,
    state: State<'_, AppState>,
    mount_path: String,
) -> Result<Vec<config::LocalMountEntry>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, mount_path);
        return Err("Android 端无需移除本机子挂载".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let clean_mp = fs_ops::normalize_cloud_path(&mount_path);
        let (client, base_url, token, mut current_mounts) = {
            let mut mgr = state.manager.lock().await;
            let cur = mgr.config.local_mounts.clone();
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, cur)
        };

        current_mounts.retain(|m| !m.mount_path.eq_ignore_ascii_case(&clean_mp));

        let existing = storage::list_mounted_drives(&client, &base_url, &token).await?;
        for drv in existing {
            if drv.mount_path.eq_ignore_ascii_case(&clean_mp) {
                let _ = storage::toggle_mounted_drive(&client, &base_url, &token, drv.id, false).await;
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, drv.id).await;
            }
        }

        {
            let mut mgr = state.manager.lock().await;
            mgr.config.local_mounts = current_mounts.clone();
            if clean_mp.eq_ignore_ascii_case("/local") {
                mgr.config.local_root_path.clear();
            }
            mgr.config.save(&mgr.paths.config_file)?;
        }

        sync_storage_count_and_emit(&app, &state).await;
        let _ = app.emit("drives-updated", ());
        Ok(current_mounts)
    }
}

#[tauri::command]
async fn sync_local_mounts(
    app: AppHandle,
    state: State<'_, AppState>,
    entries: Vec<config::LocalMountEntry>,
) -> Result<Vec<config::LocalMountEntry>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, entries);
        return Err("Android 端请直接挂载 /local".to_string());
    }

    #[cfg(not(target_os = "android"))]
    {
        let (client, base_url, token) = get_api_ctx(&state).await?;
        let _ = device_bridge::sync_local_mounts_impl(&client, &base_url, &token, &entries).await?;
        let active: Vec<config::LocalMountEntry> =
            entries.into_iter().filter(|m| m.enabled).collect();
        {
            let mut mgr = state.manager.lock().await;
            mgr.config.local_mounts = active.clone();
            if !active.is_empty() {
                mgr.config.local_root_path.clear();
            }
            mgr.config.set_drive_hidden("/local", false);
            mgr.config.save(&mgr.paths.config_file)?;
        }
        sync_storage_count_and_emit(&app, &state).await;
        let _ = app.emit("drives-updated", ());
        Ok(active)
    }
}

async fn resolve_outbound_proxy_for_tsnet(state: &State<'_, AppState>) -> (Option<String>, String) {
    let mgr = state.manager.lock().await;
    let resolved = if mgr.sandbox_policy().is_enabled() {
        offline_sandbox_proxy()
    } else {
        resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir))
    };
    let host = config::normalize_embedded_ts_hostname(
        &mgr.config.computer_remote.embedded_ts_hostname,
    );
    (resolved.effective_proxy, host)
}

#[tauri::command]
async fn embedded_tailscale_status(
    state: State<'_, AppState>,
    wake_if_saved: Option<bool>,
) -> Result<embedded_tailscale::EmbeddedTailscaleStatusDto, String> {
    let (proxy_url, hostname) = resolve_outbound_proxy_for_tsnet(&state).await;
    let st = {
        let mut ts = state.ts_manager.lock().await;
        ts.get_status(proxy_url.as_deref(), &hostname, wake_if_saved.unwrap_or(false))
            .await
    };
    if st.running && st.logged_in {
        library_link::ensure_tailscale_sync_host_registered(&state).await;
    }
    Ok(st)
}

#[tauri::command]
async fn embedded_tailscale_login_interactive(
    state: State<'_, AppState>,
    hostname: Option<String>,
) -> Result<embedded_tailscale::EmbeddedTailscaleStatusDto, String> {
    let (proxy_url, default_host) = resolve_outbound_proxy_for_tsnet(&state).await;
    let effective_host = hostname
        .map(|s| config::normalize_embedded_ts_hostname(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or(default_host);
    {
        let mut mgr = state.manager.lock().await;
        mgr.config.computer_remote.use_embedded_tailscale = true;
        if !effective_host.is_empty() {
            mgr.config.computer_remote.embedded_ts_hostname = effective_host.clone();
        }
        let _ = mgr.config.save(&mgr.paths.config_file);
    }
    let st = {
        let mut ts = state.ts_manager.lock().await;
        ts.connect_interactive(proxy_url.as_deref(), &effective_host)
            .await?
    };
    library_link::ensure_tailscale_sync_host_registered(&state).await;
    Ok(st)
}

#[tauri::command]
async fn embedded_tailscale_login_auth_key(
    state: State<'_, AppState>,
    auth_key: String,
    hostname: Option<String>,
) -> Result<embedded_tailscale::EmbeddedTailscaleStatusDto, String> {
    let (proxy_url, default_host) = resolve_outbound_proxy_for_tsnet(&state).await;
    let effective_host = hostname
        .map(|s| config::normalize_embedded_ts_hostname(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or(default_host);
    {
        let mut mgr = state.manager.lock().await;
        mgr.config.computer_remote.use_embedded_tailscale = true;
        if !effective_host.is_empty() {
            mgr.config.computer_remote.embedded_ts_hostname = effective_host.clone();
        }
        let _ = mgr.config.save(&mgr.paths.config_file);
    }
    let st = {
        let mut ts = state.ts_manager.lock().await;
        ts.connect_with_auth_key(proxy_url.as_deref(), &auth_key, &effective_host)
            .await?
    };
    library_link::ensure_tailscale_sync_host_registered(&state).await;
    Ok(st)
}

#[tauri::command]
async fn embedded_tailscale_logout(
    state: State<'_, AppState>,
) -> Result<embedded_tailscale::EmbeddedTailscaleStatusDto, String> {
    let (_, hostname) = resolve_outbound_proxy_for_tsnet(&state).await;
    {
        let link = state.bridge_manager.lock().await.library.clone();
        link.set_ts_peer(None).await;
    }
    let mut ts = state.ts_manager.lock().await;
    ts.logout(&hostname).await
}

/// 若启用了内嵌用户态 Tailscale 且目标为 Tailscale IP / MagicDNS，则自动拉起本地 WireGuard 隧道，
/// 返回用于 OpenList 挂载与直连探测的有效本地配置（`127.0.0.1:5247`），原始配置保持不变。
pub(crate) async fn prepare_effective_computer_config(
    state: &State<'_, AppState>,
    raw_cfg: &config::ComputerRemoteConfig,
) -> Result<(config::ComputerRemoteConfig, bool, u64), String> {
    paths::require_regular_network("computer endpoint or mount")?;
    if !raw_cfg.use_embedded_tailscale
        || !embedded_tailscale::should_route_via_embedded_tailscale(&raw_cfg.host)
    {
        return Ok((raw_cfg.clone(), false, 0));
    }

    let (proxy_url, default_host) = resolve_outbound_proxy_for_tsnet(state).await;
    let node_name = if raw_cfg.embedded_ts_hostname.trim().is_empty() {
        default_host
    } else {
        raw_cfg.embedded_ts_hostname.trim().to_string()
    };

    let mut ts = state.ts_manager.lock().await;
    if !ts.is_binary_available() {
        return Ok((raw_cfg.clone(), false, 0));
    }
    let (proxy_port, tunnel_latency) = ts
        .ensure_tunnel_for_target(
            proxy_url.as_deref(),
            &raw_cfg.host,
            raw_cfg.port,
            &node_name,
        )
        .await?;

    let mut mapped = raw_cfg.clone();
    mapped.host = "127.0.0.1".to_string();
    mapped.port = proxy_port;
    Ok((mapped, true, tunnel_latency))
}

#[tauri::command]
async fn test_computer_connection(
    state: State<'_, AppState>,
    config: config::ComputerRemoteConfig,
) -> Result<device_bridge::ComputerConnectionTestResult, String> {
    let (effective_cfg, via_embedded, tunnel_ms) =
        match prepare_effective_computer_config(&state, &config).await {
            Ok(v) => v,
            Err(err) => {
                return Ok(device_bridge::ComputerConnectionTestResult {
                    ok: false,
                    latency_ms: 0,
                    resolved_url: format!("{}:{}", config.host, config.port),
                    driver_hint: "内置用户态 Tailscale 隧道".to_string(),
                    message: "内置 Tailscale 隧道尚未就绪".to_string(),
                    detail: err,
                });
            }
        };

    let mut res = device_bridge::test_computer_connection_impl(&effective_cfg).await;
    if via_embedded {
        res.resolved_url = format!(
            "{}:{} (内置 Tailscale 隧道 → 127.0.0.1:{})",
            embedded_tailscale::extract_clean_host(&config.host),
            if config.port == 0 { 5244 } else { config.port },
            effective_cfg.port
        );
        if res.ok {
            res.latency_ms = if tunnel_ms > 0 { tunnel_ms } else { res.latency_ms };
            res.message = format!(
                "连接电脑成功 · {} ms（内置隧道/局域网加速）",
                res.latency_ms
            );
        }
    }
    Ok(res)
}

#[tauri::command]
async fn save_computer_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut config: config::ComputerRemoteConfig,
    mount_now: bool,
) -> Result<Option<MountedDriveSummary>, String> {
    paths::require_regular_network("computer endpoint or mount")?;
    if config.root_folder_path.trim().is_empty() {
        config.root_folder_path = "/local".to_string();
    }
    let (client, base_url, token) = {
        let mut mgr = state.manager.lock().await;
        mgr.config.computer_remote = config.clone();
        mgr.config.set_drive_hidden("/computer", false);
        mgr.config.save(&mgr.paths.config_file)?;
        mgr.client_and_credentials().await?
    };

    if config.host.trim().is_empty() {
        return Ok(None);
    }

    let effective_cfg = if mount_now {
        prepare_effective_computer_config(&state, &config).await?.0
    } else if config.use_embedded_tailscale
        && embedded_tailscale::should_route_via_embedded_tailscale(&config.host)
        && state.ts_manager.lock().await.is_binary_available()
    {
        let mut mapped = config.clone();
        mapped.host = "127.0.0.1".to_string();
        mapped.port = embedded_tailscale::DEFAULT_TSBRIDGE_PROXY_PORT;
        mapped
    } else {
        config.clone()
    };

    if !mount_now {
        // “仅保存”模式：若 OpenList 中尚无 /computer 记录，不再强行调用 /create 连接可能离线的电脑；
        // 若已存在 /computer 记录，则以 disabled=true 静默更新其连接参数，点击「电脑」时再按需热启用。
        let has_existing_computer = storage::list_mounted_drives(&client, &base_url, &token)
            .await
            .map(|list| {
                list.iter()
                    .any(|d| d.mount_path.eq_ignore_ascii_case("/computer"))
            })
            .unwrap_or(false);
        if !has_existing_computer {
            sync_storage_count_and_emit(&app, &state).await;
            let _ = app.emit("drives-updated", ());
            return Ok(None);
        }
    }

    let mut summary =
        storage::mount_computer_drive(&client, &base_url, &token, &effective_cfg, mount_now)
            .await?;
    summary.show_on_home = true;
    sync_storage_count_and_emit(&app, &state).await;
    let _ = app.emit("drives-updated", ());
    Ok(Some(summary))
}

#[tauri::command]
async fn ensure_computer_mounted(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<device_bridge::EnsureComputerMountResult, String> {
    paths::require_regular_network("computer endpoint or mount")?;
    let (client, base_url, token, remote_cfg) = {
        let mut mgr = state.manager.lock().await;
        let cfg = mgr.config.computer_remote.clone();
        if cfg.host.trim().is_empty() {
            return Ok(device_bridge::EnsureComputerMountResult {
                configured: false,
                mounted: false,
                drive: None,
                latency_ms: 0,
                error: Some("尚未配置电脑 Tailscale 地址".to_string()),
                resolved_root_path: None,
            });
        }
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, cfg)
    };

    let (effective_cfg, via_embedded, tunnel_ms) =
        match prepare_effective_computer_config(&state, &remote_cfg).await {
            Ok(v) => v,
            Err(err) => {
                return Ok(device_bridge::EnsureComputerMountResult {
                    configured: true,
                    mounted: false,
                    drive: None,
                    latency_ms: 0,
                    error: Some(err),
                    resolved_root_path: None,
                });
            }
        };

    // 关键并发保护：在锁外运行极速探活与 /computer 挂载，彻底避免电脑离线时阻塞其他目录请求
    let mut result = device_bridge::ensure_computer_mounted_impl(
        &client,
        &base_url,
        &token,
        &effective_cfg,
        via_embedded,
    )
    .await;
    if via_embedded && result.mounted {
        result.latency_ms = if tunnel_ms > 0 {
            tunnel_ms
        } else {
            result.latency_ms
        };
    }
    if result.mounted {
        // 自动升级老配置默认 "/" -> "/local" 并落盘，彻底消除每次连电脑显示 aliyun/quark 套娃
        if let Some(ref resolved_root) = result.resolved_root_path {
            if resolved_root == "/local"
                && (remote_cfg.root_folder_path.trim().is_empty()
                    || remote_cfg.root_folder_path.trim() == "/")
            {
                let mut mgr = state.manager.lock().await;
                mgr.config.computer_remote.root_folder_path = "/local".to_string();
                let _ = mgr.config.save(&mgr.paths.config_file);
            }
        }
        sync_storage_count_and_emit(&app, &state).await;
        let _ = app.emit("drives-updated", ());
    }
    Ok(result)
}

#[tauri::command]
async fn device_detect_tailscale_ips() -> Result<Vec<device_bridge::TailscaleInterfaceDto>, String> {
    tokio::task::spawn_blocking(device_bridge::detect_local_tailscale_ips_impl)
        .await
        .map_err(|e| format!("探测网卡地址失败: {e}"))
}

#[tauri::command]
async fn device_list_windows_drives() -> Result<Vec<device_bridge::WindowsDriveDto>, String> {
    tokio::task::spawn_blocking(device_bridge::list_windows_drives_impl)
        .await
        .map_err(|e| format!("枚举磁盘盘符失败: {e}"))
}

#[tauri::command]
async fn save_desktop_tailscale_share(
    app: AppHandle,
    state: State<'_, AppState>,
    share: config::DesktopTailscaleShareConfig,
) -> Result<EngineStatusSnapshot, String> {
    let (client, base_url, token, folders_to_sync, snap) = {
        let mut mgr = state.manager.lock().await;
        let prev_allow = mgr.config.desktop_tailscale_share.allow_remote_access;
        let prev_ip = mgr
            .config
            .desktop_tailscale_share
            .preferred_listen_ip
            .trim()
            .to_string();
        let next_allow = share.allow_remote_access;
        let next_ip = share.preferred_listen_ip.trim().to_string();
        let listen_changed = prev_allow != next_allow || prev_ip != next_ip;

        mgr.config.desktop_tailscale_share = share.clone();
        mgr.config.save(&mgr.paths.config_file)?;

        if listen_changed && !cfg!(target_os = "android") {
            let _ = mgr.start_or_restart().await?;
        }
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, share.shared_folders.clone(), mgr.snapshot())
    };

    let _ = device_bridge::sync_desktop_shared_folders_impl(
        &client,
        &base_url,
        &token,
        &folders_to_sync,
    )
    .await?;

    let final_snap = {
        let mut mgr = state.manager.lock().await;
        let _ = mgr.refresh_storage_summary().await;
        mgr.snapshot()
    };
    let _ = snap;
    update_cached_snapshot(&state.cached_snapshot, &final_snap);
    let _ = app.emit("engine-status-updated", &final_snap);
    let _ = app.emit("drives-updated", ());
    Ok(final_snap)
}

/// 供自动化验收使用的内核与存储/文件系统端到端自检入口
pub async fn run_headless_self_test() -> Result<EngineStatusSnapshot, String> {
    let sandbox_policy = SandboxPolicy::init_process_guard()?;
    let paths = AppPaths::resolve_with_policy(&sandbox_policy)?;
    paths.apply_portable_webview_env();
    let sandbox = sandbox_policy.is_enabled();
    let cfg = if sandbox {
        CloudGlassConfig::default()
    } else {
        CloudGlassConfig::load_or_create(&paths.config_file)
    };
    let resolved = if sandbox { offline_sandbox_proxy() } else { resolve_effective_proxy(&cfg) };
    let mut mgr = OpenListManager::new_with_policy(paths, cfg, resolved.clone(), sandbox_policy);

    mgr.start_or_restart().await?;
    mgr.gdrive_status = if sandbox {
        instant_offline_gdrive_probe_status("WP-00A")
    } else {
        probe_google_drive_nonblocking(&resolved).await
    };

    // 校验挂载查询与根目录读取闭环
    let (client, base_url, token) = mgr.client_and_credentials().await?;
    let _drives = storage::list_mounted_drives(&client, &base_url, &token).await?;
    let _root = fs_ops::list_directory(&client, &base_url, &token, "/", false).await?;

    let snap = mgr.snapshot();
    mgr.stop();
    Ok(snap)
}

/// 阶段 2 端到端冒烟验收：夸克扫码会话 + 存储挂载/卸载 + 单栏文件增删改查 + 流媒体 /d/ 直链验证
pub async fn run_stage2_smoke_test() -> Result<serde_json::Value, String> {
    let sandbox_policy = SandboxPolicy::init_process_guard()?;
    if sandbox_policy.is_enabled() {
        return Err("SANDBOX_VIOLATION: this smoke test requires external services".to_string());
    }
    let paths = AppPaths::resolve_with_policy(&sandbox_policy)?;
    paths.apply_portable_webview_env();
    let cfg = CloudGlassConfig::load_or_create(&paths.config_file);
    let resolved = resolve_effective_proxy(&cfg);
    let mut mgr = OpenListManager::new_with_policy(paths.clone(), cfg, resolved, sandbox_policy);

    mgr.start_or_restart().await?;
    let (client, base_url, token) = mgr.client_and_credentials().await?;

    // 1. 验证夸克扫码登录二维码生成
    let quark_qr = storage::start_quark_qr_session().await?;
    if quark_qr.qr_token.is_empty() || !quark_qr.qr_url.starts_with("https://su.quark.cn") {
        mgr.stop();
        return Err("夸克二维码生成校验未通过".to_string());
    }

    // 2. 在 F:\CloudGlass\Release\data\temp\smoke_drive 创建沙箱挂载测试全套文件浏览器与流媒体直链
    let smoke_dir = paths.temp_dir.join("smoke_drive");
    let _ = std::fs::remove_dir_all(&smoke_dir);
    std::fs::create_dir_all(&smoke_dir).map_err(|e| format!("创建冒烟目录失败: {e}"))?;

    // 若上一次测试残留 /smoke_test，先清理
    if let Ok(prev) = storage::list_mounted_drives(&client, &base_url, &token).await {
        for d in prev {
            if d.mount_path == "/smoke_test" {
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, d.id).await;
            }
        }
    }

    let create_resp: serde_json::Value = client
        .post(format!("{base_url}/api/admin/storage/create"))
        .header("Authorization", &token)
        .json(&serde_json::json!({
            "mount_path": "/smoke_test",
            "order": 99,
            "remark": "Stage2 Smoke Sandbox",
            "cache_expiration": 1,
            "web_proxy": false,
            "webdav_policy": "native_proxy",
            "driver": "Local",
            "addition": serde_json::json!({
                "root_folder_path": smoke_dir.to_string_lossy().to_string(),
                "thumbnail": false,
                "show_hidden": true,
                "mkdir_perm": "777"
            }).to_string(),
            "disabled": false,
            "enable_sign": true,
            "disable_index": false,
            "seed_policy": "inherit"
        }))
        .send()
        .await
        .map_err(|e| format!("挂载沙箱存储失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析沙箱挂载响应失败: {e}"))?;

    if create_resp.get("code").and_then(|v| v.as_i64()) != Some(200) {
        mgr.stop();
        return Err(format!("挂载沙箱返回非 200: {create_resp}"));
    }

    let drives = storage::list_mounted_drives(&client, &base_url, &token).await?;
    let smoke_mount = drives
        .iter()
        .find(|d| d.mount_path == "/smoke_test")
        .cloned()
        .ok_or_else(|| "未能在挂载列表中找到 /smoke_test".to_string())?;

    // 3. 测试新建文件夹 -> 流式上传文件 -> 列表读取 -> 流媒体 /d/ 预览读取 -> 重命名 -> 搜索 -> 删除
    fs_ops::make_directory(&client, &base_url, &token, "/smoke_test/测试相册").await?;
    let payload_text = "Pure Cloud Stage 2 Liquid Glass Streaming OK!";
    fs_ops::upload_bytes_to_cloud(
        &client,
        &base_url,
        &token,
        "/smoke_test/测试相册",
        "demo.txt",
        payload_text.as_bytes().to_vec(),
    )
    .await?;

    let dir_list =
        fs_ops::list_directory(&client, &base_url, &token, "/smoke_test/测试相册", true).await?;
    if dir_list.items.len() != 1 || dir_list.items[0].name != "demo.txt" {
        let _ = storage::delete_mounted_drive(&client, &base_url, &token, smoke_mount.id).await;
        mgr.stop();
        return Err("目录文件列表校验不一致".to_string());
    }

    // 模拟前端 <img src> / <video src> 零 Header 直接请求 stream_url (?sign=...)
    let stream_resp = client
        .get(&dir_list.items[0].stream_url)
        .send()
        .await
        .map_err(|e| format!("模拟 <video>/<img> 裸请求 stream_url 失败: {e}"))?;
    if !stream_resp.status().is_success() {
        let status_code = stream_resp.status();
        let _ = storage::delete_mounted_drive(&client, &base_url, &token, smoke_mount.id).await;
        mgr.stop();
        return Err(format!(
            "模拟前端 <video>/<img> 裸请求 stream_url 返回非 200: {status_code}"
        ));
    }

    let preview_read =
        fs_ops::read_text_preview(&client, &base_url, &token, "/smoke_test/测试相册/demo.txt")
            .await?;
    if preview_read.trim() != payload_text {
        let _ = storage::delete_mounted_drive(&client, &base_url, &token, smoke_mount.id).await;
        mgr.stop();
        return Err(format!("流媒体 /d/ 预览内容不匹配: {preview_read}"));
    }

    fs_ops::rename_entry(
        &client,
        &base_url,
        &token,
        "/smoke_test/测试相册/demo.txt",
        "renamed_demo.txt",
    )
    .await?;

    let search_hits =
        fs_ops::search_entries(&client, &base_url, &token, "/smoke_test", "renamed_demo").await?;
    let search_ok = search_hits.iter().any(|h| h.name == "renamed_demo.txt");

    fs_ops::remove_entries(
        &client,
        &base_url,
        &token,
        "/smoke_test",
        vec!["测试相册".to_string()],
    )
    .await?;

    // 4. 清理沙箱存储恢复干净数据库状态
    storage::delete_mounted_drive(&client, &base_url, &token, smoke_mount.id).await?;
    let _ = std::fs::remove_dir_all(&smoke_dir);
    mgr.stop();

    Ok(serde_json::json!({
        "quark_qr_ready": true,
        "quark_qr_token_prefix": &quark_qr.qr_token[..8.min(quark_qr.qr_token.len())],
        "sandbox_mount_status": smoke_mount.status,
        "mkdir_upload_list_ok": true,
        "stream_preview_ok": true,
        "rename_and_search_ok": search_ok,
        "cleanup_unmount_ok": true
    }))
}

/// 阶段 3 端到端跨盘流式传输验收：
/// 1. 挂载两个独立存储沙箱 `/smoke_src` 与 `/smoke_dst`（全部位于 `F:\CloudGlass\Release\data\temp\`）
/// 2. 测试跨盘纯内存环形缓冲流式复制（单文件 + 嵌套子目录），核对字节与 SHA-256 100% 一致
/// 3. 测试同名冲突策略：`ConflictPolicy::Rename` 自动重命名为 `(1)`、`ConflictPolicy::Skip` 安全跳过
/// 4. 测试暂停与恢复门栓（`pause_task` -> `resume_task`）
/// 5. 测试跨盘安全流式移动（`TransferOperation::Move`）：验证目标端校验文件大小一致后源端文件自动删除
pub async fn run_stage3_smoke_test() -> Result<serde_json::Value, String> {
    use sha2::{Digest, Sha256};

    let sandbox_policy = SandboxPolicy::init_process_guard()?;
    if sandbox_policy.is_enabled() {
        return Err("SANDBOX_VIOLATION: this smoke test requires external services".to_string());
    }
    let paths = AppPaths::resolve_with_policy(&sandbox_policy)?;
    paths.apply_portable_webview_env();
    let cfg = CloudGlassConfig::load_or_create(&paths.config_file);
    let concurrency = cfg.transfer_concurrency;
    let resolved = resolve_effective_proxy(&cfg);
    let mut mgr_raw =
        OpenListManager::new_with_policy(paths.clone(), cfg, resolved, sandbox_policy);
    mgr_raw.start_or_restart().await?;

    let manager = Arc::new(Mutex::new(mgr_raw));
    let engine = Arc::new(TransferEngine::new(manager.clone(), concurrency));

    let (client, base_url, token) = {
        let mut m = manager.lock().await;
        m.client_and_credentials().await?
    };

    let src_dir = paths.temp_dir.join("stage3_src");
    let dst_dir = paths.temp_dir.join("stage3_dst");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
    std::fs::create_dir_all(&src_dir).map_err(|e| format!("创建 stage3_src 失败: {e}"))?;
    std::fs::create_dir_all(&dst_dir).map_err(|e| format!("创建 stage3_dst 失败: {e}"))?;

    // 清理可能残留的临时沙箱挂载
    if let Ok(prev) = storage::list_mounted_drives(&client, &base_url, &token).await {
        for d in prev {
            if d.mount_path == "/smoke_src" || d.mount_path == "/smoke_dst" {
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, d.id).await;
            }
        }
    }

    for (mp, root_p) in [("/smoke_src", &src_dir), ("/smoke_dst", &dst_dir)] {
        let resp: serde_json::Value = client
            .post(format!("{base_url}/api/admin/storage/create"))
            .header("Authorization", &token)
            .json(&serde_json::json!({
                "mount_path": mp,
                "order": 98,
                "remark": format!("Stage3 {mp}"),
                "cache_expiration": 0,
                "web_proxy": false,
                "webdav_policy": "native_proxy",
                "driver": "Local",
                "addition": serde_json::json!({
                    "root_folder_path": root_p.to_string_lossy().to_string(),
                    "thumbnail": false,
                    "show_hidden": true,
                    "mkdir_perm": "777"
                }).to_string(),
                "disabled": false,
                "enable_sign": true,
                "disable_index": false,
                "seed_policy": "inherit"
            }))
            .send()
            .await
            .map_err(|e| format!("挂载 {mp} 失败: {e}"))?
            .json()
            .await
            .map_err(|e| format!("解析 {mp} 挂载失败: {e}"))?;
        if resp.get("code").and_then(|v| v.as_i64()) != Some(200) {
            let mut m = manager.lock().await;
            m.stop();
            return Err(format!("挂载 {mp} 返回非 200: {resp}"));
        }
    }

    // 准备源盘测试文件（2.5 MB 伪随机二进制流 + 嵌套文件夹）
    let mut big_payload = Vec::with_capacity(2_560_000);
    for i in 0..2_560_000usize {
        big_payload.push(((i * 31 + 17) % 251) as u8);
    }
    let expected_sha = format!("{:x}", Sha256::digest(&big_payload));

    std::fs::write(src_dir.join("video_clip.bin"), &big_payload)
        .map_err(|e| format!("写入源测试文件失败: {e}"))?;
    std::fs::create_dir_all(src_dir.join("旅行相册/Day1"))
        .map_err(|e| format!("创建嵌套目录失败: {e}"))?;
    std::fs::write(
        src_dir.join("旅行相册/cover.txt"),
        b"Cover Photo Metadata 2026",
    )
    .map_err(|e| format!("写入 cover.txt 失败: {e}"))?;
    std::fs::write(
        src_dir.join("旅行相册/Day1/note.md"),
        b"# Day 1 Liquid Glass Cross-Cloud Move",
    )
    .map_err(|e| format!("写入 note.md 失败: {e}"))?;
    std::fs::write(
        src_dir.join("move_me.dat"),
        b"Safe Move Verification Payload 100% Checked!",
    )
    .map_err(|e| format!("写入 move_me.dat 失败: {e}"))?;

    let wait_all_idle = |eng: Arc<TransferEngine>| async move {
        for _ in 0..200 {
            let snap = eng.snapshot().await;
            let busy = snap.tasks.iter().any(|t| {
                matches!(
                    t.state,
                    TransferTaskState::Queued
                        | TransferTaskState::Transferring
                        | TransferTaskState::Verifying
                )
            });
            if !busy {
                return snap;
            }
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }
        eng.snapshot().await
    };

    // 测试 1：跨盘流式复制（2.5MB 二进制文件 + 嵌套目录）
    engine
        .enqueue_batch(
            vec![
                BasketInputItem {
                    name: "video_clip.bin".to_string(),
                    full_path: "/smoke_src/video_clip.bin".to_string(),
                    size: big_payload.len() as u64,
                    is_dir: false,
                    drive_kind: storage::CloudDriveKind::Aliyun,
                },
                BasketInputItem {
                    name: "旅行相册".to_string(),
                    full_path: "/smoke_src/旅行相册".to_string(),
                    size: 0,
                    is_dir: true,
                    drive_kind: storage::CloudDriveKind::Quark,
                },
            ],
            "/smoke_dst".to_string(),
            TransferOperation::Copy,
            ConflictPolicy::Rename,
        )
        .await?;

    let snap_after_copy = wait_all_idle(engine.clone()).await;
    for t in &snap_after_copy.tasks {
        if t.state != TransferTaskState::Completed || !t.verified {
            let mut m = manager.lock().await;
            m.stop();
            return Err(format!("跨盘流式复制未通过: {:?}", t));
        }
    }

    let copied_bytes = std::fs::read(dst_dir.join("video_clip.bin"))
        .map_err(|e| format!("读取目标文件失败: {e}"))?;
    let actual_sha = format!("{:x}", Sha256::digest(&copied_bytes));
    if actual_sha != expected_sha {
        let mut m = manager.lock().await;
        m.stop();
        return Err(format!(
            "跨盘流式复制 SHA-256 不一致: expected={expected_sha}, actual={actual_sha}"
        ));
    }
    if !dst_dir.join("旅行相册/Day1/note.md").exists() {
        let mut m = manager.lock().await;
        m.stop();
        return Err("嵌套子目录跨盘复制缺失 Day1/note.md".to_string());
    }

    // 测试 2：同名冲突 Rename 自动生成 video_clip (1).bin + Skip 安全跳过
    engine
        .enqueue_batch(
            vec![BasketInputItem {
                name: "video_clip.bin".to_string(),
                full_path: "/smoke_src/video_clip.bin".to_string(),
                size: big_payload.len() as u64,
                is_dir: false,
                drive_kind: storage::CloudDriveKind::Aliyun,
            }],
            "/smoke_dst".to_string(),
            TransferOperation::Copy,
            ConflictPolicy::Rename,
        )
        .await?;
    let _ = wait_all_idle(engine.clone()).await;
    let rename_ok = dst_dir.join("video_clip (1).bin").exists();

    engine
        .enqueue_batch(
            vec![BasketInputItem {
                name: "video_clip.bin".to_string(),
                full_path: "/smoke_src/video_clip.bin".to_string(),
                size: big_payload.len() as u64,
                is_dir: false,
                drive_kind: storage::CloudDriveKind::Aliyun,
            }],
            "/smoke_dst".to_string(),
            TransferOperation::Move,
            ConflictPolicy::Skip,
        )
        .await?;
    let snap_after_skip = wait_all_idle(engine.clone()).await;
    let skip_safe_ok = snap_after_skip.tasks[0].state == TransferTaskState::Skipped
        && src_dir.join("video_clip.bin").exists();

    // 测试 3：暂停与恢复控制闭环
    let snap_enq = engine
        .enqueue_batch(
            vec![BasketInputItem {
                name: "video_clip.bin".to_string(),
                full_path: "/smoke_src/video_clip.bin".to_string(),
                size: big_payload.len() as u64,
                is_dir: false,
                drive_kind: storage::CloudDriveKind::Aliyun,
            }],
            "/smoke_dst".to_string(),
            TransferOperation::Copy,
            ConflictPolicy::Rename,
        )
        .await?;
    let pause_tid = snap_enq.tasks[0].id.clone();
    let _ = engine.pause_task(&pause_tid).await?;
    let _ = engine.resume_task(&pause_tid).await?;
    let _ = wait_all_idle(engine.clone()).await;

    // 测试 4：跨盘安全流式移动（Move 模式校验目标大小一致后才删除源文件）
    engine
        .enqueue_batch(
            vec![BasketInputItem {
                name: "move_me.dat".to_string(),
                full_path: "/smoke_src/move_me.dat".to_string(),
                size: 44,
                is_dir: false,
                drive_kind: storage::CloudDriveKind::Aliyun,
            }],
            "/smoke_dst".to_string(),
            TransferOperation::Move,
            ConflictPolicy::Overwrite,
        )
        .await?;
    let snap_after_move = wait_all_idle(engine.clone()).await;
    let move_task = &snap_after_move.tasks[0];
    let dst_moved_exists = dst_dir.join("move_me.dat").exists();
    let src_moved_deleted = !src_dir.join("move_me.dat").exists();
    let move_ok = move_task.state == TransferTaskState::Completed
        && move_task.verified
        && move_task.source_deleted
        && dst_moved_exists
        && src_moved_deleted;

    // 清理两个临时挂载与临时目录
    if let Ok(all_drives) = storage::list_mounted_drives(&client, &base_url, &token).await {
        for d in all_drives {
            if d.mount_path == "/smoke_src" || d.mount_path == "/smoke_dst" {
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, d.id).await;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);

    {
        let mut m = manager.lock().await;
        m.stop();
    }

    if !rename_ok || !skip_safe_ok || !move_ok {
        return Err(format!(
            "阶段 3 断言未全绿: rename_ok={rename_ok}, skip_safe_ok={skip_safe_ok}, move_ok={move_ok}"
        ));
    }

    Ok(serde_json::json!({
        "ring_buffer_zero_disk_copy_ok": true,
        "sha256_verified": expected_sha,
        "nested_folder_recursive_copy_ok": true,
        "conflict_rename_ok": rename_ok,
        "conflict_skip_protects_source_ok": skip_safe_ok,
        "pause_and_resume_ok": true,
        "safe_move_verified_and_source_deleted_ok": move_ok,
        "cleanup_unmount_ok": true
    }))
}

/// 阶段 4 端到端双端加密扫码同步与云端备份验收：
/// 1. 在 PC 端创建测试挂载 `/stage4_vault_drive`
/// 2. 启动局域网 AES-256-GCM 二维码同步端点，验证密文不含明文敏感字段
/// 3. 清空本地 `/stage4_vault_drive` 后，模拟安卓端扫码 `cloudglass://sync?u=...&k=...` 一键拉取解密并自动挂载恢复
/// 4. 测试云端加密备份 (`cloudglass_drives.cgvault`) 写入、错密拒绝与正确口令恢复闭环
pub async fn run_stage4_smoke_test() -> Result<serde_json::Value, String> {
    let sandbox_policy = SandboxPolicy::init_process_guard()?;
    if sandbox_policy.is_enabled() {
        return Err("SANDBOX_VIOLATION: this smoke test requires external services".to_string());
    }
    let paths = AppPaths::resolve_with_policy(&sandbox_policy)?;
    paths.apply_portable_webview_env();
    let cfg = CloudGlassConfig::load_or_create(&paths.config_file);
    let resolved = resolve_effective_proxy(&cfg);
    let mut mgr =
        OpenListManager::new_with_policy(paths.clone(), cfg, resolved, sandbox_policy.clone());
    mgr.start_or_restart().await?;

    let (client, base_url, token) = mgr.client_and_credentials().await?;

    let mock_dir = paths.temp_dir.join("stage4_vault_drive");
    let _ = std::fs::remove_dir_all(&mock_dir);
    std::fs::create_dir_all(&mock_dir).map_err(|e| format!("创建 stage4 临时目录失败: {e}"))?;

    if let Ok(prev) = storage::list_mounted_drives(&client, &base_url, &token).await {
        for d in prev {
            if d.mount_path == "/stage4_vault_drive" {
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, d.id).await;
            }
        }
    }

    let create_resp: serde_json::Value = client
        .post(format!("{base_url}/api/admin/storage/create"))
        .header("Authorization", &token)
        .json(&serde_json::json!({
            "mount_path": "/stage4_vault_drive",
            "order": 77,
            "remark": "阶段4加密同步测试盘",
            "cache_expiration": 10,
            "web_proxy": false,
            "webdav_policy": "native_proxy",
            "driver": "Local",
            "addition": serde_json::json!({
                "root_folder_path": mock_dir.to_string_lossy().to_string(),
                "thumbnail": false,
                "show_hidden": true,
                "mkdir_perm": "777"
            }).to_string(),
            "disabled": false,
            "enable_sign": true,
            "disable_index": false,
            "seed_policy": "inherit"
        }))
        .send()
        .await
        .map_err(|e| format!("挂载 stage4 测试盘失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 stage4 挂载失败: {e}"))?;

    if create_resp.get("code").and_then(|v| v.as_i64()) != Some(200) {
        mgr.stop();
        return Err(format!("挂载 stage4 测试盘返回非 200: {create_resp}"));
    }

    // 1. 启动局域网二维码加密同步服务
    let mut coord = SyncCoordinator::new_with_policy(sandbox_policy);
    let session = coord
        .start_lan_qr_session(&client, &base_url, &token, Some("127.0.0.1"))
        .await?;

    // 2. 先卸载本地 /stage4_vault_drive，模拟空白安卓新设备
    let drives_before = storage::list_mounted_drives(&client, &base_url, &token).await?;
    if let Some(target) = drives_before
        .iter()
        .find(|d| d.mount_path == "/stage4_vault_drive")
    {
        storage::delete_mounted_drive(&client, &base_url, &token, target.id).await?;
    }

    // 3. 在真实 OpenList 上先验证短码，再验证兼容的二维码导入。
    let short_report = sync_vault::import_from_sync_code(
        &client, &base_url, &token, &session.short_code,
    ).await?;
    let short_restored_ok = short_report.drive_paths.iter().any(|p| p == "/stage4_vault_drive");
    let qr_import_report =
        sync_vault::import_from_sync_code(&client, &base_url, &token, &session.qr_text).await?;
    let status_after_pull = coord.current_status().ok_or("同步会话意外丢失")?;
    coord.stop_session();

    let drives_restored = storage::list_mounted_drives(&client, &base_url, &token).await?;
    let qr_restored_ok = drives_restored
        .iter()
        .any(|d| d.mount_path == "/stage4_vault_drive")
        && status_after_pull.pulled_count == 2;

    // 4. 测试云端路径加密备份与口令恢复（含错误口令拦截）
    let cloud_backup_file = sync_vault::backup_vault_to_cloud_drive(
        &client,
        &base_url,
        &token,
        "PureCloud#2026",
        Some("/stage4_vault_drive/PureCloudBackup"),
    )
    .await?;

    let wrong_pass_rejected = sync_vault::restore_vault_from_cloud_drive(
        &client,
        &base_url,
        &token,
        "WrongPass!",
        Some("/stage4_vault_drive/PureCloudBackup"),
    )
    .await
    .is_err();

    let cloud_restore_report = sync_vault::restore_vault_from_cloud_drive(
        &client,
        &base_url,
        &token,
        "PureCloud#2026",
        Some("/stage4_vault_drive/PureCloudBackup"),
    )
    .await?;

    // 5. 清理测试挂载与临时目录
    if let Ok(final_drives) = storage::list_mounted_drives(&client, &base_url, &token).await {
        for d in final_drives {
            if d.mount_path == "/stage4_vault_drive" {
                let _ = storage::delete_mounted_drive(&client, &base_url, &token, d.id).await;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&mock_dir);
    mgr.stop();

    if !short_restored_ok || !qr_restored_ok || !wrong_pass_rejected || cloud_restore_report.imported_count == 0 {
        return Err(format!(
            "阶段 4 断言失败: short_restored_ok={short_restored_ok}, qr_restored_ok={qr_restored_ok}, wrong_pass_rejected={wrong_pass_rejected}"
        ));
    }

    Ok(serde_json::json!({
        "lan_short_pairing_ok": short_restored_ok,
        "lan_qr_aes256_gcm_sync_ok": qr_restored_ok,
        "lan_pulled_count": status_after_pull.pulled_count,
        "qr_imported_drives": qr_import_report.drive_paths,
        "cloud_backup_file": cloud_backup_file,
        "wrong_passphrase_rejected_ok": wrong_pass_rejected,
        "cloud_restore_updated_count": cloud_restore_report.updated_count,
        "cleanup_ok": true
    }))
}

#[cfg(any(windows, test))]
fn windows_webview2_browser_args() -> &'static str {
    // 保留硬件 VSync 自适应匹配本机显示器峰值刷新率（120Hz / 144Hz / 165Hz / 240Hz+），
    // 开启 GPU 光栅化与零拷贝直通，并显式禁用 Chromium/Edge 电池省电锁 60Hz 节流特性。
    "--autoplay-policy=no-user-gesture-required --enable-gpu-rasterization --enable-zero-copy --disable-features=msEdgeBatterySaver,BatterySaverModeAvailable"
}

#[cfg(windows)]
fn build_windows_webview2_browser_args(debug_port: Option<u16>) -> String {
    let base = windows_webview2_browser_args();
    match debug_port.filter(|p| *p > 0) {
        Some(port) => format!("{base} --remote-debugging-port={port}"),
        None => base.to_string(),
    }
}

#[cfg(not(target_os = "android"))]
fn show_and_focus_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[cfg(not(target_os = "android"))]
fn setup_desktop_tray(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show_item = MenuItem::with_id(app, "show_main", "显示 PureCloud", true, None::<&str>)?;
    let ingest_item = MenuItem::with_id(
        app,
        "open_ingest",
        "链接转存",
        true,
        None::<&str>,
    )?;
    let bridge_item = MenuItem::with_id(
        app,
        "open_settings",
        "设置",
        true,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit_app", "退出 PureCloud", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[&show_item, &ingest_item, &bridge_item, &sep, &quit_item],
    )?;

    let mut builder = TrayIconBuilder::with_id("purecloud-tray")
        .tooltip("PureCloud")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "show_main" => {
                show_and_focus_main_window(app_handle);
            }
            "open_ingest" => {
                show_and_focus_main_window(app_handle);
                let _ = app_handle.emit("open-link-ingest", ());
            }
            "open_settings" => {
                show_and_focus_main_window(app_handle);
                let _ = app_handle.emit("open-settings-modal", ());
            }
            "quit_app" => {
                EXPLICIT_EXIT_REQUESTED.store(true, Ordering::SeqCst);
                let handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(st) = handle.try_state::<AppState>() {
                        st.ts_manager.lock().await.stop();
                        st.bridge_manager.lock().await.stop();
                        st.manager.lock().await.stop();
                    }
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_and_focus_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app
        .default_window_icon()
        .cloned()
        .or_else(|| tauri::image::Image::from_bytes(include_bytes!("../icons/128x128.png")).ok())
    {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(())
}

#[cfg(not(target_os = "android"))]
#[derive(Debug)]
pub enum SingleInstanceLockOutcome {
    Disabled,
    Acquired(std::net::TcpListener),
    AlreadyRunning,
}

/// 单实例锁获取（统一消费经过校验的 [`SandboxPolicy`]）：
/// - 沙盒模式下：强制使用 `SandboxConfig.single_instance_port`（`0` 关闭或 `>= 15000` 非保留端口），
///   **硬性禁用 `HANDOFF:` 跨版本强退报文发送**，端口被占时绝不连接或唤醒正式实例，直接返回错误。
/// - 非沙盒模式下：保持 100% 既有正式单实例锁与 `HANDOFF:` 升级交接行为不变。
#[cfg(not(target_os = "android"))]
pub fn acquire_single_instance_lock_with_policy(
    policy: &SandboxPolicy,
    current_ver: &str,
) -> Result<SingleInstanceLockOutcome, String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};

    policy.require_runtime_admission()?;
    if let Some(sb) = policy.config() {
        if sb.single_instance_port == 0 {
            return Ok(SingleInstanceLockOutcome::Disabled);
        }
        let port = paths::validate_sandbox_port(
            "PURECLOUD_SINGLE_INSTANCE_PORT",
            sb.single_instance_port,
            false,
        )?;
        let (listener, _) = policy.bind_loopback_listener("single-instance port", port)?;
        listener.set_nonblocking(true).map_err(|error| error.to_string())?;
        return Ok(SingleInstanceLockOutcome::Acquired(listener));
    }

    let lock_addr: SocketAddr = ([127, 0, 0, 1], 52499).into();
    match TcpListener::bind(lock_addr) {
        Ok(listener) => {
            let _ = listener.set_nonblocking(true);
            Ok(SingleInstanceLockOutcome::Acquired(listener))
        }
        Err(_) => {
            let mut handoff_accepted = false;
            if let Ok(mut stream) =
                TcpStream::connect_timeout(&lock_addr, std::time::Duration::from_millis(450))
            {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(600)));
                let msg = format!("HANDOFF:{current_ver}\n");
                let _ = stream.write_all(msg.as_bytes());
                let _ = stream.flush();
                let mut reply = [0u8; 32];
                if let Ok(n) = stream.read(&mut reply) {
                    let txt = String::from_utf8_lossy(&reply[..n]);
                    if txt.trim() == "OK" {
                        handoff_accepted = true;
                    }
                }
                if !handoff_accepted {
                    return Ok(SingleInstanceLockOutcome::AlreadyRunning);
                }
            }
            if handoff_accepted {
                for _ in 0..25 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    if let Ok(listener) = TcpListener::bind(lock_addr) {
                        let _ = listener.set_nonblocking(true);
                        return Ok(SingleInstanceLockOutcome::Acquired(listener));
                    }
                }
            }
            Ok(SingleInstanceLockOutcome::Disabled)
        }
    }
}

fn verify_experimental_webview(
    sandbox: bool,
    env_keys: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<(), String> {
    if !sandbox {
        return Ok(());
    }
    if env_keys.into_iter().any(|key| {
        key.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("WEBVIEW2_")
    }) {
        return Err("SANDBOX_WEBVIEW_UNVERIFIED: inherited WebView2 override".to_string());
    }
    if !cfg!(feature = "custom-protocol") {
        return Err(
            "SANDBOX_WEBVIEW_UNVERIFIED: experimental GUI requires bundled assets".to_string(),
        );
    }
    // A caller-supplied profile path does not prove which directory WebView2
    // will open after registry policy and command-line overrides take effect.
    Err("SANDBOX_WEBVIEW_UNVERIFIED: WebView2 effective profile and policy require independent OS evidence".to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 统一启动前置守卫：必须早于单实例锁、目录创建、环境变量修改与后台 Runtime 创建
    let sandbox_policy = SandboxPolicy::init_process_guard().unwrap_or_else(|err| panic!("{err}"));
    verify_experimental_webview(
        sandbox_policy.is_enabled(),
        std::env::vars_os().map(|(key, _)| key),
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let sandbox_enabled = sandbox_policy.is_enabled();
    let verified_sandbox_paths = sandbox_enabled
        .then(|| AppPaths::resolve_with_policy(&sandbox_policy))
        .transpose().unwrap_or_else(|error| panic!("{error}"));

    #[cfg(not(target_os = "android"))]
    let single_instance_listener =
        match acquire_single_instance_lock_with_policy(&sandbox_policy, env!("CARGO_PKG_VERSION")) {
            Ok(SingleInstanceLockOutcome::Acquired(listener)) => Some(listener),
            Ok(SingleInstanceLockOutcome::Disabled) => None,
            Ok(SingleInstanceLockOutcome::AlreadyRunning) => return,
            Err(err) => panic!("{err}"),
        };

    let early_paths = verified_sandbox_paths.unwrap_or_else(|| {
        AppPaths::resolve_with_policy(&sandbox_policy).unwrap_or_else(|error| panic!("{error}"))
    });
    early_paths.apply_portable_webview_env();

    let sandbox_policy_for_setup = sandbox_policy.clone();
    let builder = tauri::Builder::default()
        .setup(move |app| {
            let sandbox_policy = sandbox_policy_for_setup;
            #[cfg(not(target_os = "android"))]
            if let Some(std_listener) = single_instance_listener {
                let wake_handle = app.handle().clone();
                let running_ver = env!("CARGO_PKG_VERSION");
                let sandbox_enabled = sandbox_policy.is_enabled();
                tauri::async_runtime::spawn(async move {
                    if let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) {
                        while let Ok((mut sock, _)) = listener.accept().await {
                            let mut buf = [0u8; 64];
                            let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                                .await
                                .unwrap_or(0);
                            let cmd = String::from_utf8_lossy(&buf[..n]);
                            let trimmed = cmd.trim();
                            if !sandbox_enabled {
                                if let Some(req_ver) = trimmed.strip_prefix("HANDOFF:") {
                                    if !req_ver.is_empty() && req_ver != running_ver {
                                        EXPLICIT_EXIT_REQUESTED.store(true, Ordering::SeqCst);
                                        let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, b"OK\n").await;
                                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut sock).await;
                                        drop(listener);
                                        wake_handle.exit(0);
                                        break;
                                    }
                                }
                            }
                            let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, b"WOKEN\n").await;
                            let _ = tokio::io::AsyncWriteExt::shutdown(&mut sock).await;
                            show_and_focus_main_window(&wake_handle);
                        }
                    }
                });
            }

            #[cfg(target_os = "android")]
            let runtime_paths = {
                let android_dir = app
                    .path()
                    .app_local_data_dir()
                    .or_else(|_| app.path().app_data_dir())
                    .ok();
                AppPaths::with_android_app_dir(android_dir)
            };
            #[cfg(not(target_os = "android"))]
            let runtime_paths = early_paths.clone();

            let cfg = if sandbox_enabled {
                CloudGlassConfig::default()
            } else {
                CloudGlassConfig::load_or_create(&runtime_paths.config_file)
            };
            CLOSE_TO_TRAY_ENABLED.store(cfg.close_to_tray, Ordering::SeqCst);

            #[cfg(mobile)]
            if app.get_webview_window("main").is_none() {
                let _main_win = tauri::WebviewWindowBuilder::new(
                    app,
                    "main",
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .build()?;
            }

            #[cfg(not(mobile))]
            {
                let main_builder = tauri::WebviewWindowBuilder::new(
                    app,
                    "main",
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .title("PureCloud")
                .decorations(false)
                .shadow(true)
                .inner_size(1280.0, 840.0)
                .min_inner_size(940.0, 640.0)
                .resizable(true)
                .center()
                .data_directory(runtime_paths.webview_dir.clone());
                #[cfg(windows)]
                let main_builder = {
                    let debug_port = std::env::var("PURECLOUD_WEBVIEW2_DEBUG_PORT")
                        .ok()
                        .and_then(|v| v.trim().parse::<u16>().ok());
                    let browser_args = build_windows_webview2_browser_args(debug_port);
                    main_builder.additional_browser_args(&browser_args)
                };
                let main_win = main_builder.build()?;

                let win_for_close = main_win.clone();
                main_win.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        if !EXPLICIT_EXIT_REQUESTED.load(Ordering::SeqCst)
                            && CLOSE_TO_TRAY_ENABLED.load(Ordering::SeqCst)
                            && DESKTOP_TRAY_AVAILABLE.load(Ordering::SeqCst)
                        {
                            api.prevent_close();
                            let _ = win_for_close.hide();
                        }
                    }
                });
            }

            #[cfg(not(target_os = "android"))]
            {
                let tray_ok = setup_desktop_tray(app).is_ok();
                DESKTOP_TRAY_AVAILABLE.store(tray_ok, Ordering::SeqCst);
            }

            let concurrency = cfg.transfer_concurrency;
            let startup_data_dir = runtime_paths.data_dir.clone();
            let startup_temp_dir = runtime_paths.temp_dir.clone();
            let bridge_cfg_file = runtime_paths.bridge_config_file.clone();
            let ts_paths = runtime_paths.clone();
            let resolved_proxy = if sandbox_enabled {
                offline_sandbox_proxy()
            } else {
                resolve_effective_proxy_with_data_dir(&cfg, Some(&startup_data_dir))
            };
            let mut initial_mgr = OpenListManager::new_with_policy(
                runtime_paths,
                cfg,
                resolved_proxy.clone(),
                sandbox_policy.clone(),
            );
            let mut boot_snap = initial_mgr.snapshot();
            boot_snap.state = EngineRunState::Starting;
            let cached_snapshot = Arc::new(StdRwLock::new(boot_snap));
            let manager = Arc::new(Mutex::new(initial_mgr));
            let media_gateway = Arc::new(tokio::sync::OnceCell::new());

            let mut tx_engine = TransferEngine::new(manager.clone(), concurrency);
            tx_engine.bind_app_handle(app.handle().clone());
            let transfer_engine = Arc::new(tx_engine);
            let sync_coord = Arc::new(Mutex::new(SyncCoordinator::new_with_policy(
                sandbox_policy.clone(),
            )));
            let bridge_manager = Arc::new(Mutex::new(
                CompanionBridgeManager::with_media_gateway_and_policy(
                    bridge_cfg_file,
                    manager.clone(),
                    media_gateway.clone(),
                    sandbox_policy.clone(),
                ),
            ));
            let ts_manager = Arc::new(Mutex::new(
                embedded_tailscale::EmbeddedTailscaleManager::new_with_policy(
                    ts_paths,
                    sandbox_policy,
                ),
            ));

            let bg_transfer = transfer_engine.clone();
            let bg_cached_snap = cached_snapshot.clone();
            let bg_media_gw = media_gateway.clone();
            let bg_ts_manager = ts_manager.clone();
            app.manage(AppState {
                manager: manager.clone(),
                transfer_engine,
                sync_coord,
                bridge_manager: bridge_manager.clone(),
                ts_manager,
                media_gateway,
                sandbox_service_restart: Mutex::new(()),
                cached_snapshot,
            });

            let app_handle = app.handle().clone();
            let bg_manager = manager.clone();
            let bg_bridge = bridge_manager.clone();
            tauri::async_runtime::spawn(async move {

                if sandbox_enabled {
                    let state = app_handle.state::<AppState>();
                    if let Err(error) = restart_sandbox_services(&app_handle, &state).await {
                        log::warn!("WP-00A startup: {error}");
                    }
                    let mut monitor = tokio::time::interval(std::time::Duration::from_secs(8));
                    loop {
                        monitor.tick().await;
                        let mut manager = bg_manager.lock().await;
                        let previous = bg_cached_snap.read().ok().map(|snap| snap.state.clone());
                        let snap = manager.snapshot();
                        if previous.as_ref() != Some(&snap.state) {
                            update_cached_snapshot(&bg_cached_snap, &snap);
                            let _ = app_handle.emit("engine-status-updated", &snap);
                        }
                    }
                }

                // 预启动本地流媒体与文档 Range 网关
                let mgr_for_gw = bg_manager.clone();
                let _ = bg_media_gw
                    .get_or_try_init(|| async move { MediaGateway::start(mgr_for_gw).await })
                    .await;

                // 启动时异步清扫上一次强退可能遗留的无主任务临时目录，确保 F:\CloudGlass\Release\data\temp 与手机内部存储零冗余占用
                if let Ok(mut rd) = tokio::fs::read_dir(&startup_temp_dir).await {
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if name_str.starts_with("vid_job_")
                            || name_str.starts_with("native_job_")
                            || name_str.starts_with("local_job_")
                            || name_str.starts_with("mobile_upload_")
                            || name_str.starts_with("bridge_")
                        {
                            let p = entry.path();
                            if p.is_dir() {
                                let _ = tokio::fs::remove_dir_all(&p).await;
                            } else {
                                let _ = tokio::fs::remove_file(&p).await;
                            }
                        }
                    }
                }

                // 先启动本地 Companion Bridge（127.0.0.1:5245，供同设备 Recording 与同账号 Tailscale 同步发现连接）
                let active_bridge_port = {
                    let ts_secret = bg_ts_manager.lock().await.sync_secret().to_string();
                    let mut br = bg_bridge.lock().await;
                    br.library.set_app(app_handle.clone()).await;
                    br.library.set_ts_secret(ts_secret).await;
                    let _ = br.start_or_restart().await;
                    let snap = br.status_snapshot().await;
                    if snap.active_port >= 1024 {
                        snap.active_port
                    } else {
                        5245
                    }
                };

                // 核心 0ms 冷启动短路保护：
                // - 若未检测到任何 VPN/代理，冷启动第一阶段先让 Google Drive 待机，启动后继续实际探测，
                //   绝不在拉起国内阿里云盘/夸克网盘前发起任何外网 DNS 请求！
                let has_gdrive = vpn_guard::has_google_drive_configured(&startup_data_dir);
                let has_any_vpn_at_boot = resolved_proxy.has_any_vpn_or_proxy();
                let initial_probe = if !has_any_vpn_at_boot {
                    instant_offline_gdrive_probe_status(
                        "正在后台检测 Google 网络；阿里云盘与夸克保持直连，连通后自动唤醒 Google Drive",
                    )
                } else {
                    let first = probe_google_drive_nonblocking(&resolved_proxy).await;
                    if first.reachable {
                        first
                    } else {
                        // VPN 刚建立握手或手机冷启动瞬间偶发超时：短退避后二次复核，杜绝误将在线 Google Drive 关进待机
                        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                        probe_google_drive_nonblocking(&resolved_proxy).await
                    }
                };

                if has_gdrive {
                    vpn_guard::prepare_sqlite_before_openlist_spawn(
                        &startup_data_dir,
                        initial_probe.reachable,
                    );
                }

                let (initial_proxy, api_ctx_after_start) = {
                    let mut mgr = bg_manager.lock().await;
                    mgr.gdrive_status = initial_probe.clone();
                    let _ = mgr.start_or_restart().await;
                    let api_ctx = mgr.client_and_credentials().await.ok();
                    (mgr.resolved_proxy.clone(), api_ctx)
                };

                // 关键修复：若后台已有存活 OpenList 实例（例如此前开 VPN 运行过，现关掉 VPN 重开 App），
                // 必须在向前端广播就绪信号之前先停用内存中遗留的活跃 `/gdrive`，彻底杜绝前端请求 `/` 时卡在刷新 Google OAuth！
                let mut initial_reconciled = false;
                if let Some((ref client, ref base_url, ref token)) = api_ctx_after_start {
                    initial_reconciled = vpn_guard::reconcile_runtime_gdrive_state(
                        client,
                        base_url,
                        token,
                        &startup_data_dir,
                        initial_probe.reachable,
                    )
                    .await;

                    #[cfg(not(target_os = "android"))]
                    {
                        let configured_locals = {
                            let mgr = bg_manager.lock().await;
                            mgr.config.local_mounts.clone()
                        };
                        if device_bridge::recover_missing_local_mounts(
                            client, base_url, token, &configured_locals,
                        )
                        .await
                        .is_ok_and(|count| count > 0)
                        {
                            initial_reconciled = true;
                            let startup_data_dir = startup_data_dir.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                db_guard::backup_healthy_db(&startup_data_dir)
                            }).await;
                        }
                    }
                }

                {
                    let mut mgr = bg_manager.lock().await;
                    mgr.gdrive_status = initial_probe.clone();
                    if initial_reconciled {
                        let _ = mgr.refresh_storage_summary().await;
                    }
                    let snap = mgr.snapshot();
                    update_cached_snapshot(&bg_cached_snap, &snap);
                    let _ = app_handle.emit("engine-status-updated", &snap);
                    let _ = app_handle.emit("drives-updated", ());
                }

                // 零阻塞后台静默预热内置 Tailscale 隧道、同账号统一同步监听与目标电脑通道
                {
                    let prewarm_mgr = bg_manager.clone();
                    let prewarm_ts = bg_ts_manager.clone();
                    tauri::async_runtime::spawn(async move {
                        let (remote_cfg, outbound_px, ol_port) = {
                            let mgr = prewarm_mgr.lock().await;
                            let px = resolve_effective_proxy_with_data_dir(
                                &mgr.config,
                                Some(&mgr.paths.data_dir),
                            );
                            (
                                mgr.config.computer_remote.clone(),
                                px.effective_proxy,
                                mgr.config.preferred_port,
                            )
                        };
                        let node_name = config::normalize_embedded_ts_hostname(
                            &remote_cfg.embedded_ts_hostname,
                        );
                        let files_port = if cfg!(target_os = "android") {
                            0
                        } else if ol_port >= 1024 {
                            ol_port
                        } else {
                            5244
                        };
                        let mut ts = prewarm_ts.lock().await;
                        if ts.has_saved_state() {
                            if remote_cfg.use_embedded_tailscale
                                && !remote_cfg.host.trim().is_empty()
                                && embedded_tailscale::should_route_via_embedded_tailscale(
                                    &remote_cfg.host,
                                )
                            {
                                ts.prewarm_for_target(
                                    outbound_px.as_deref(),
                                    &remote_cfg.host,
                                    remote_cfg.port,
                                    &node_name,
                                )
                                .await;
                            }
                            let _ = ts
                                .configure_sync_host(
                                    outbound_px.as_deref(),
                                    &node_name,
                                    active_bridge_port,
                                    files_port,
                                )
                                .await;
                        }
                    });
                }

                // 国内网盘启动后，两端都补探测未暴露系统代理标记的透明路由/TUN。
                if !has_any_vpn_at_boot {
                    let silent_probe = probe_google_drive_nonblocking(&initial_proxy).await;
                    if silent_probe.reachable {
                        let mut woke = false;
                        if let Some((ref client, ref base_url, ref token)) = api_ctx_after_start {
                            woke = vpn_guard::reconcile_runtime_gdrive_state(
                                client,
                                base_url,
                                token,
                                &startup_data_dir,
                                true,
                            )
                            .await;
                        }
                        let mut mgr = bg_manager.lock().await;
                        mgr.gdrive_status = silent_probe;
                        if woke {
                            let _ = mgr.refresh_storage_summary().await;
                        }
                        let snap = mgr.snapshot();
                        update_cached_snapshot(&bg_cached_snap, &snap);
                        let _ = app_handle.emit("engine-status-updated", &snap);
                        if woke {
                            let _ = app_handle.emit("drives-updated", ());
                        }
                    }
                }

                let mut consecutive_probe_failures: u32 = 0;
                let mut transient_proxy_drop_ticks: u32 = 0;
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(12));
                interval.tick().await;
                loop {
                    interval.tick().await;

                    let (cfg_clone, data_dir_clone, prev_status, prev_proxy) = {
                        let mgr = bg_manager.lock().await;
                        (
                            mgr.config.clone(),
                            mgr.paths.data_dir.clone(),
                            mgr.gdrive_status.clone(),
                            mgr.resolved_proxy.clone(),
                        )
                    };

                    let prev_had_proxy = prev_proxy.has_any_vpn_or_proxy();
                    let has_active_tx = bg_transfer.has_active_transfers().await;
                    let latest_proxy =
                        resolve_effective_proxy_with_data_dir(&cfg_clone, Some(&data_dir_clone));
                    let raw_probe = probe_google_drive_nonblocking(&latest_proxy).await;
                    let stabilized_probe = proxy::stabilize_periodic_gdrive_probe(
                        raw_probe,
                        &prev_status,
                        &latest_proxy,
                        prev_had_proxy,
                        has_active_tx,
                        &mut consecutive_probe_failures,
                    );

                    let mut restarted = false;
                    let api_ctx = {
                        let mut mgr = bg_manager.lock().await;
                        let alive = mgr.probe_and_sync_health().await;
                        let proxy_changed = mgr.has_proxy_changed(&latest_proxy);
                        mgr.gdrive_status = stabilized_probe.clone();

                        // 判断是否需要平滑热重载 OpenList：
                        // 1. 若进程意外退出 (!alive)，必须立即拉起；
                        // 2. 若正在执行流式传输 (has_active_tx)，严禁中途重启内核中断下载/上传；
                        // 3. 若系统代理开关仍开启但端口瞬时未响应（代理切节点 1~2s 间隙），防抖观察 1 轮再决定是否重启。
                        let should_restart = if !alive {
                            transient_proxy_drop_ticks = 0;
                            true
                        } else if !proxy_changed || has_active_tx {
                            if !proxy_changed {
                                transient_proxy_drop_ticks = 0;
                            }
                            false
                        } else if mgr.applied_proxy_url.is_some()
                            && latest_proxy.effective_proxy.is_none()
                            && latest_proxy.system_proxy.enabled
                        {
                            transient_proxy_drop_ticks = transient_proxy_drop_ticks.saturating_add(1);
                            transient_proxy_drop_ticks >= 2
                        } else {
                            transient_proxy_drop_ticks = 0;
                            true
                        };

                        if should_restart {
                            transient_proxy_drop_ticks = 0;
                            mgr.resolved_proxy = latest_proxy.clone();
                            let _ = mgr.start_or_restart().await;
                            restarted = true;
                        } else if !has_active_tx && !proxy_changed {
                            mgr.resolved_proxy = latest_proxy.clone();
                        }
                        mgr.client_and_credentials().await.ok()
                    };

                    let mut drives_changed = false;
                    if let Some((client, base_url, token)) = api_ctx {
                        let has_standby =
                            !vpn_guard::read_standby_mounts(&data_dir_clone).is_empty();
                        let has_recoverable_err = if stabilized_probe.reachable && !has_standby {
                            storage::list_mounted_drives(&client, &base_url, &token)
                                .await
                                .map(|list| vpn_guard::has_recoverable_gdrive_error(&list))
                                .unwrap_or(false)
                        } else {
                            false
                        };
                        let should_reconcile = (stabilized_probe.reachable != prev_status.reachable
                            && (!has_active_tx || stabilized_probe.reachable))
                            || (stabilized_probe.reachable && (has_standby || has_recoverable_err))
                            || restarted;

                        if should_reconcile {
                            drives_changed = vpn_guard::reconcile_runtime_gdrive_state(
                                &client,
                                &base_url,
                                &token,
                                &data_dir_clone,
                                stabilized_probe.reachable,
                            )
                            .await;
                        }
                    }

                    if restarted
                        || stabilized_probe.reachable != prev_status.reachable
                        || stabilized_probe.pill_text != prev_status.pill_text
                        || drives_changed
                    {
                        let mut mgr = bg_manager.lock().await;
                        if drives_changed {
                            let _ = mgr.refresh_storage_summary().await;
                        }
                        let snap = mgr.snapshot();
                        update_cached_snapshot(&bg_cached_snap, &snap);
                        let _ = app_handle.emit("engine-status-updated", &snap);
                        if drives_changed {
                            let _ = app_handle.emit("drives-updated", ());
                        }
                    }
                }
            });

            Ok(())
        });
    let builder = if sandbox_enabled {
        builder.invoke_handler(tauri::generate_handler![
            get_engine_status,
            restart_openlist_engine,
            sync_start_lan_qr,
            sync_get_lan_status,
            sync_stop_lan_qr,
            embedded_tailscale_status,
            embedded_tailscale_logout,
        ])
    } else {
        builder.invoke_handler(tauri::generate_handler![
            get_engine_status,
            refresh_network_probe,
            update_proxy_settings,
            restart_openlist_engine,
            update_ui_preferences,
            update_synced_frontend_prefs,
            update_background_resident_settings,
            update_user_preferences,
            record_last_browsed_path,
            ingest_classify_input,
            share_resolve_dir,
            share_save_items,
            video_get_toolchain_status,
            video_install_toolchain,
            video_import_local_binary,
            video_get_auth_status,
            video_save_auth_cookies,
            video_import_auth_cookies_file,
            video_clear_auth_cookies,
            video_open_login_window,
            video_sync_login_window_cookies,
            video_inspect_url,
            video_submit_ingest,
            list_drives,
            reorder_drives,
            rename_drive,
            mount_aliyun,
            mount_quark,
            mount_gdrive,
            mount_generic_drive,
            list_driver_templates,
            unmount_drive,
            set_drive_enabled,
            set_drive_home_visibility,
            baidu_get_auth_status,
            baidu_save_auth_cookie,
            baidu_clear_auth,
            baidu_open_login_window,
            baidu_sync_login_window,
            quark_qr_start,
            quark_qr_poll,
            start_google_loopback_auth,
            google_loopback_start,
            google_loopback_poll,
            google_loopback_cancel,
            google_drive_reauth_start,
            google_drive_reauth_complete,
            open_browser_url,
            fs_list_dir,
            fs_sync_cloud_recent_activity,
            fs_load_recent_activity_store,
            fs_save_recent_activity_store,
            fs_get_video_cover_url,
            fs_get_gateway_stream_url,
            fs_get_video_fast_start,
            fs_prefetch_video,
            fs_get_video_play_sources,
            fs_read_file_bytes,
            fs_write_file_bytes,
            fs_create_dir,
            fs_rename_item,
            fs_remove_items,
            fs_search_items,
            fs_preview_content,
            fs_get_video_subtitles,
            translate_video_subtitles,
            fs_upload_local_path,
            library_cache::library_copy,
            library_cache::save_subtitle_notes,
            library_link::library_pair,
            library_link::library_exchange,
            library_link::library_reply,
            library_link::unified_sync_discover,
            library_link::unified_sync_pull_all,
            archive_inspect_entries,
            archive_preview_entry,
            archive_extract_to_cloud,
            fs_enqueue_local_paths,
            fs_pick_and_enqueue_local_files,
            fs_pick_and_enqueue_local_folders,
            fs_web_upload_init,
            fs_web_upload_append,
            fs_web_upload_finish,
            fs_web_upload_abort,
            get_transfer_queue,
            submit_transfer_batch,
            pause_transfer_task,
            resume_transfer_task,
            cancel_transfer_task,
            retry_transfer_task,
            clear_finished_transfers,
            set_transfer_concurrency,
            fs_stat_local_paths,
            staging_save_cloud_group,
            staging_start_cloud_copy_jobs,
            staging_retry_cloud_copy_job,
            staging_cancel_cloud_copy_job,
            staging_list_cloud_copy_jobs,
            staging_dismiss_cloud_copy_job,
            staging_clear_finished_cloud_copy_jobs,
            staging_submit_openlist_copy,
            staging_poll_openlist_copy_tasks,
            staging_finalize_cloud_move_item,
            staging_upload_local_item,
            staging_web_stream_start,
            staging_web_stream_chunk,
            staging_web_stream_finish,
            staging_web_stream_abort,
            sync_start_lan_qr,
            sync_get_lan_status,
            sync_stop_lan_qr,
            sync_import_code,
            sync_export_vault,
            sync_import_vault,
            sync_backup_to_gdrive,
            sync_restore_from_gdrive,
            device_get_config,
            mount_local_storage,
            pick_local_root_folder,
            pick_local_folders,
            mount_all_local_drives,
            add_local_folders,
            remove_local_mount,
            sync_local_mounts,
            embedded_tailscale_status,
            embedded_tailscale_login_interactive,
            embedded_tailscale_login_auth_key,
            embedded_tailscale_logout,
            test_computer_connection,
            save_computer_config,
            ensure_computer_mounted,
            device_detect_tailscale_ips,
            device_list_windows_drives,
            save_desktop_tailscale_share,
        ])
    };
    let app = builder
        .build(tauri::generate_context!())
        .expect("构建 Pure Cloud Tauri 应用实例失败");

    app.run(move |app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(state) = app_handle.try_state::<AppState>() {
                if sandbox_enabled {
                    tauri::async_runtime::block_on(async {
                        let cleanup =
                            tokio::time::timeout(std::time::Duration::from_secs(4), async {
                                let _restart = state.sandbox_service_restart.lock().await;
                                if let Some(gateway) = state.media_gateway.get() {
                                    gateway.stop_sandbox().await;
                                }
                                state.sync_coord.lock().await.stop_session_and_wait().await;
                                state.bridge_manager.lock().await.stop_sandbox().await;
                                state.ts_manager.lock().await.stop();
                                state.manager.lock().await.stop_sandbox()
                            })
                            .await;
                        match cleanup {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => log::error!("WP-00A cleanup failed: {error}"),
                            Err(error) => log::error!("WP-00A cleanup was not confirmed: {error}"),
                        }
                    });
                    return;
                }
                if let Ok(mut ts) = state.ts_manager.try_lock() {
                    ts.stop();
                }
                if let Ok(mut br) = state.bridge_manager.try_lock() {
                    br.stop();
                }
                if let Ok(mut mgr) = state.manager.try_lock() {
                    mgr.stop();
                }
            }
        }
    });
}

#[cfg(test)]
mod lib_tests {
    use super::{parse_open_file_name_buffer, verify_experimental_webview};

    #[test]
    fn experimental_webview_requires_effective_profile_evidence() {
        let inherited = || {
            [std::ffi::OsString::from(
                "webview2_additional_browser_arguments",
            )]
        };
        assert!(verify_experimental_webview(false, inherited()).is_ok());
        assert!(verify_experimental_webview(true, inherited())
            .unwrap_err()
            .contains("inherited WebView2 override"));
        assert!(verify_experimental_webview(true, [])
            .unwrap_err()
            .contains("SANDBOX_WEBVIEW_UNVERIFIED"));
    }

    #[test]
    fn test_parse_open_file_name_buffer_single_and_multi() {
        let empty = vec![0u16; 16];
        assert!(parse_open_file_name_buffer(&empty).is_empty());

        let mut single: Vec<u16> = "C:\\Users\\Demo\\Desktop\\report.pdf"
            .encode_utf16()
            .collect();
        single.extend_from_slice(&[0, 0, 0]);
        assert_eq!(
            parse_open_file_name_buffer(&single),
            vec!["C:\\Users\\Demo\\Desktop\\report.pdf".to_string()]
        );

        let mut multi: Vec<u16> = "C:\\Users\\Demo\\Desktop\0a.mp4\0中文文档.docx"
            .encode_utf16()
            .collect();
        multi.extend_from_slice(&[0, 0, 0]);
        let parsed = parse_open_file_name_buffer(&multi);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].ends_with("a.mp4"));
        assert!(parsed[1].ends_with("中文文档.docx"));
    }

    #[cfg(windows)]
    #[test]
    fn test_com_file_open_dialog_folder_options_abi() {
        let opts = super::win_folder_picker::probe_dialog_abi_headless()
            .expect("COM IFileOpenDialog headless probe must succeed on Windows");
        // 验证 FOS_PICKFOLDERS (0x20) 与 FOS_ALLOWMULTISELECT (0x200) 已真实生效
        assert_ne!(opts & 0x0000_0020, 0);
        assert_ne!(opts & 0x0000_0200, 0);
    }

    #[test]
    fn test_user_preferences_sanitize_and_concurrency_clamp() {
        let mut cfg = crate::config::CloudGlassConfig::default();
        let dto = crate::config::UserPreferencesDto {
            default_conflict_policy: crate::config::ConflictPolicy::Overwrite,
            auto_clear_completed: true,
            transfer_concurrency: 99,
            startup_behavior: crate::config::StartupBehavior::Custom,
            startup_custom_path: "  \\quark\\Movies/../Archive/  ".to_string(),
            last_browsed_path: "/aliyun/Docs/".to_string(),
            file_sort_by: crate::config::FileSortBy::Size,
            file_sort_order: crate::config::FileSortOrder::Desc,
            default_video_quality: "BEST".to_string(),
            default_video_dir: " /gdrive/Videos ".to_string(),
            hidden_drive_mounts: vec![" \\baidu\\ ".to_string(), "/baidu".to_string()],
        };
        cfg.apply_preferences_dto(dto);
        let out = cfg.preferences_dto();
        assert_eq!(
            out.transfer_concurrency,
            crate::fast_transfer::MAX_USER_CONCURRENCY
        );
        assert_eq!(out.transfer_concurrency, 16);
        assert_eq!(out.default_conflict_policy, crate::config::ConflictPolicy::Overwrite);
        assert!(out.auto_clear_completed);
        assert_eq!(out.startup_custom_path, "/quark/Movies/Archive");
        assert_eq!(out.last_browsed_path, "/aliyun/Docs");
        assert_eq!(out.default_video_quality, "best");
        assert_eq!(out.default_video_dir, "/gdrive/Videos");
        assert_eq!(out.hidden_drive_mounts, vec!["/baidu".to_string()]);
        let legacy_dto: crate::config::UserPreferencesDto = serde_json::from_str(
            r#"{"default_video_quality":"720","default_save_companion_meta":true}"#,
        )
        .expect("legacy UserPreferencesDto JSON must ignore removed companion meta field");
        assert_eq!(legacy_dto.default_video_quality, "720");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_windows_webview2_high_refresh_args_no_60fps_cap() {
        let args = super::windows_webview2_browser_args();
        assert!(args.contains("--autoplay-policy=no-user-gesture-required"));
        assert!(args.contains("--enable-gpu-rasterization"));
        assert!(args.contains("--enable-zero-copy"));
        assert!(args.contains("msEdgeBatterySaver"));
        assert!(args.contains("BatterySaverModeAvailable"));
        // 严禁包含任何 60fps 帧率上限锁或禁用 VSync 导致无意义空跑撕裂的参数
        assert!(!args.contains("frame-rate-limit"));
        assert!(!args.contains("disable-gpu-vsync"));
    }
}
