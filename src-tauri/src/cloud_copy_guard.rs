use crate::config::ConflictPolicy;
use crate::fs_ops::{
    build_unlimited_local_upload_client, encode_cloud_path_for_url, join_cloud_path,
    list_directory, make_directory, move_entries, normalize_cloud_path, remove_entries,
    rename_entry,
};
use crate::staging_bridge::{
    build_openlist_control_client, cancel_openlist_copy_tasks, compute_non_conflicting_name,
    fetch_openlist_copy_tasks, format_diagnostic_error, is_hard_business_rejection,
    open_routed_cloud_source_response, task_name_matches_item, validate_mounted_cloud_dir,
    wake_gdrive_if_involved, CloudStagingEntryInput, OpenListCopyTaskSnapshot,
};
use crate::storage::{cached_mount_paths, list_mounted_drives, CloudDriveKind};
use crate::transfer::{MemoryRingBuffer, TransferEngine, TransferOperation};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// 枚举目录 / 建目录每层节流间隔（兼顾高速创建与阿里云盘 / 夸克防风控）
const DIR_OP_THROTTLE_MS: u64 = 80;
/// OpenList 复制队列轮询间隔
const COPY_POLL_INTERVAL_MS: u64 = 500;
/// 递归最大目录深度（防止异常挂载环导致死循环）
const MAX_TREE_DEPTH: usize = 32;
/// 错误详情最大保留条数
const MAX_MISMATCH_DETAILS: usize = 12;
/// 跨盘大文件流式传输单任务环形缓冲上限（32 MB 高吞吐流水线缓冲，消除多路 Range 滑窗背压停等）
const DIRECT_STREAM_RING_BYTES: usize = 32 * 1024 * 1024;
/// 全局跨盘大文件并发槽位上限（12 路，彻底解除此前写死 3 路导致的并发闲置与 30 MB/s 瓶颈）
const GLOBAL_CROSS_CLOUD_SLOTS: usize = 12;

static CROSS_CLOUD_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn cross_cloud_semaphore() -> &'static Arc<Semaphore> {
    CROSS_CLOUD_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(GLOBAL_CROSS_CLOUD_SLOTS)))
}

/// 判断跨盘传输是否应优先绕过 OpenList `POST /api/fs/copy` 直接走 Rust 干净流式 / 多线程 Range 并发管道：
/// 1. 源端为远程电脑 (`/computer`) 时：启用电脑直链分块 Range + 本机物理直写 + 真断点续传；
/// 2. 目标为本机磁盘 (`/local`) 且源为云盘时：跳过 OpenList 单流 copy，直接启用全网盘多线程 Range 物理直写（突破 3~4 MB/s 单流限速）；
/// 3. 目标为夸克网盘 (`/quark`) 且源为其他网盘时：避开 OpenList 透传脏 SHA1 报错 `invalid file [sha1 非法]` 与限流超时。
pub fn needs_rust_direct_stream_copy(src_dir: &str, dst_dir: &str) -> bool {
    let src_kind = CloudDriveKind::from_driver_or_path("", src_dir);
    let dst_kind = CloudDriveKind::from_driver_or_path("", dst_dir);
    (src_kind == CloudDriveKind::Computer && dst_kind != CloudDriveKind::Computer)
        || (dst_kind == CloudDriveKind::Local && src_kind != CloudDriveKind::Local)
        || (dst_kind == CloudDriveKind::Quark && src_kind != CloudDriveKind::Quark)
}

/// 判断 OpenList `POST /api/fs/copy` 返回的报错是否适合无缝回退到 Rust 干净流式通道自动补传
pub fn should_fallback_to_rust_stream(err: &str) -> bool {
    if is_hard_business_rejection(err) {
        return false;
    }
    let lower = err.to_ascii_lowercase();
    lower.contains("sha1")
        || err.contains("sha1 非法")
        || lower.contains("invalid file")
        || lower.contains("callback admission")
        || lower.contains("temporary capacity unavailable")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("broken pipe")
        || lower.contains("connection reset")
        || lower.contains("unexpected eof")
        || lower.contains("403")
}

/// 判断路径是否涉及国内限流敏感网盘（阿里云盘 / 夸克网盘）
fn involves_rate_limited_domestic_drive(src_dir: &str, dst_dir: &str) -> bool {
    matches!(
        CloudDriveKind::from_driver_or_path("", src_dir),
        CloudDriveKind::Aliyun | CloudDriveKind::Quark
    ) || matches!(
        CloudDriveKind::from_driver_or_path("", dst_dir),
        CloudDriveKind::Aliyun | CloudDriveKind::Quark
    )
}

/// 可随时响应取消信号的全局跨盘并发槽位申请
async fn acquire_cross_cloud_slot(
    cancel_flag: &AtomicBool,
) -> Result<OwnedSemaphorePermit, String> {
    let sem = cross_cloud_semaphore().clone();
    loop {
        check_cancelled(Some(cancel_flag))?;
        match tokio::time::timeout(Duration::from_millis(120), sem.clone().acquire_owned()).await {
            Ok(Ok(permit)) => {
                check_cancelled(Some(cancel_flag))?;
                return Ok(permit);
            }
            Ok(Err(_)) => return Err("跨盘传输并发池已关闭".to_string()),
            Err(_) => continue,
        }
    }
}

fn format_speed_brief(bps: u64) -> String {
    if bps >= 1024 * 1024 {
        format!("{:.1} MB/s", bps as f64 / (1024.0 * 1024.0))
    } else if bps >= 1024 {
        format!("{:.0} KB/s", bps as f64 / 1024.0)
    } else {
        String::new()
    }
}

fn format_bytes_brief(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone)]
struct DirectFileProgress {
    transferred: u64,
    speed_bps: u64,
    stage: &'static str, // "streaming" | "retrying" | "reconnecting" | "resumed" | "finalizing"
    note: Option<String>,
}

fn parse_content_range_start_for_stream(header_val: &str) -> Option<u64> {
    let rest = header_val.trim().strip_prefix("bytes")?.trim();
    let (range_part, _) = rest.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

/// Rust 零脏 Hash、免 `callback_concurrency` 直连流式 / 电脑分块直写单文件跨盘复制：
/// 1. 当 `Computer -> 本机可写 Local` 时：启用零中转分块 Range 并发直写（`.part` 断点续传 + 15s 停滞快速自愈），跳过手机端 OpenList 双重代理；
/// 2. 当 `Computer -> 云盘` 时：优先直连电脑 `raw_url` 并在读流发生抖动时原地 `Range` 字节级续传，不中断目标云盘 `PUT /api/fs/put`；
/// 3. 当其他跨盘（如 阿里云盘 -> 夸克网盘）时：通过 `open_routed_cloud_source_response` 免代理直连拉流 -> 16MB 内存环形缓冲 -> 干净 `PUT /api/fs/put`。
#[allow(clippy::too_many_arguments)]
async fn stream_copy_single_file_direct<F>(
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    effective_proxy: Option<&str>,
    src_sub_dir: &str,
    dst_sub_dir: &str,
    file_name: &str,
    dst_file_name: &str,
    hint_size: u64,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<u64, String>
where
    F: Fn(DirectFileProgress) + Send + Sync + 'static,
{
    let src_full_path = join_cloud_path(src_sub_dir, file_name);
    let target_name = if dst_file_name.trim().is_empty() {
        file_name
    } else {
        dst_file_name
    };
    let dst_full_path = join_cloud_path(dst_sub_dir, target_name);
    let src_drive = CloudDriveKind::from_driver_or_path("", &src_full_path);
    let dst_drive = CloudDriveKind::from_driver_or_path("", &dst_full_path);
    let on_progress = Arc::new(on_progress);

    // 快车道 1：电脑 -> 本机 Local（例如把电脑文件拉到手机 Download）
    // 完全跳过手机 OpenList `/d/computer` 代理层与 `PUT /api/fs/put` 回环层，采用分块 Range 并发直写 + 真断点续传！
    if src_drive == CloudDriveKind::Computer && dst_drive == CloudDriveKind::Local {
        if let Some(local_fs_dir) = crate::computer_pull::resolve_local_storage_fs_dir(
            control_client,
            base_url,
            token,
            dst_sub_dir,
        )
        .await
        {
            let cb_ref = on_progress.clone();
            let got = crate::computer_pull::download_computer_file_to_local_direct(
                control_client,
                base_url,
                token,
                &src_full_path,
                &local_fs_dir,
                target_name,
                hint_size,
                cancel_flag,
                move |p| {
                    let note = match p.stage {
                        "resumed" => Some(format!("{} · 断点续传", p.route_label)),
                        "reconnecting" => Some(match p.reconnecting_chunk {
                            Some(idx) => {
                                format!("网络抖动 · 续传第 {idx}/{} 块", p.total_chunks)
                            }
                            None => "网络抖动 · 自动续传中".to_string(),
                        }),
                        "finalizing" => Some("正在校验落盘...".to_string()),
                        _ => Some(p.route_label.to_string()),
                    };
                    cb_ref(DirectFileProgress {
                        transferred: p.transferred_bytes,
                        speed_bps: p.speed_bps,
                        stage: p.stage,
                        note,
                    });
                },
            )
            .await
            .map_err(|e| format_diagnostic_error(&e))?;

            // 主动刷新本地 OpenList 目录缓存，确保后续 1:1 字节对账与前端列表即时可见
            let _ = list_directory(control_client, base_url, token, dst_sub_dir, true).await;
            return Ok(got);
        }
    }

    // 快车道 1b（PC-BUG-009）：任意云盘 -> 本机 Local，跳过 OpenList 单流 copy 与回环 PUT，
    // 直接走全网盘直链 raw_url + 多线程 HTTP Range (4~8 路) 物理直写落盘，单文件提速 4~8 倍！
    if src_drive != CloudDriveKind::Computer
        && src_drive != CloudDriveKind::Local
        && dst_drive == CloudDriveKind::Local
    {
        if let Some(local_fs_dir) = crate::computer_pull::resolve_local_storage_fs_dir(
            control_client,
            base_url,
            token,
            dst_sub_dir,
        )
        .await
        {
            if let Ok(mut spec) = crate::fast_transfer::resolve_cloud_download_spec(
                control_client,
                base_url,
                token,
                &src_full_path,
                &src_drive,
            )
            .await
            {
                if spec.exact_size == 0 && hint_size > 0 {
                    spec.exact_size = hint_size;
                }
                let target_fs_path = local_fs_dir.join(target_name);
                let cb_ref = on_progress.clone();
                let cli_c = control_client.clone();
                let base_c = base_url.to_string();
                let tok_c = token.to_string();
                let src_c = src_full_path.clone();
                let drv_c = src_drive.clone();

                let _permit = acquire_cross_cloud_slot(cancel_flag).await?;
                let got = crate::fast_transfer::download_direct_url_to_local_multi_range(
                    spec,
                    effective_proxy,
                    &target_fs_path,
                    6,
                    cancel_flag,
                    move || {
                        let cli_r = cli_c.clone();
                        let base_r = base_c.clone();
                        let tok_r = tok_c.clone();
                        let src_r = src_c.clone();
                        let drv_r = drv_c.clone();
                        async move {
                            crate::fast_transfer::resolve_cloud_download_spec(
                                &cli_r, &base_r, &tok_r, &src_r, &drv_r,
                            )
                            .await
                        }
                    },
                    move |p| {
                        let route_note = if p.workers > 1 {
                            format!("{} 路并发 Range 直连落盘", p.workers)
                        } else if p.is_direct_cdn {
                            "高速直连落盘".to_string()
                        } else {
                            "本地流式落盘".to_string()
                        };
                        cb_ref(DirectFileProgress {
                            transferred: p.transferred_bytes,
                            speed_bps: p.speed_bps,
                            stage: "streaming",
                            note: Some(route_note),
                        });
                    },
                )
                .await
                .map_err(|e| format_diagnostic_error(&e))?;

                let _ = list_directory(control_client, base_url, token, dst_sub_dir, true).await;
                return Ok(got);
            }
        }
    }

    let _permit = acquire_cross_cloud_slot(cancel_flag).await?;

    let max_attempts = 3usize;
    let mut last_err = String::new();

    for attempt in 1..=max_attempts {
        check_cancelled(Some(cancel_flag))?;

        if attempt > 1 {
            // 重试前先尝试清理目标端可能残留的半截文件，并退避等待避免撞限流
            let _ = remove_entries(
                control_client,
                base_url,
                token,
                dst_sub_dir,
                vec![target_name.to_string()],
            )
            .await;
            let backoff_ms = (attempt as u64 - 1) * 2000;
            sleep_interruptible(backoff_ms, Some(cancel_flag)).await?;
            on_progress(DirectFileProgress {
                transferred: 0,
                speed_bps: 0,
                stage: "retrying",
                note: Some(format!("网络波动自动重试中 ({attempt}/{max_attempts})...")),
            });
        }

        let attempt_res: Result<u64, String> = async {
            // 快车道 2（PC-BUG-009）：云盘 -> 云盘大文件 (>=4MB) 优先启用源端 4~6 路并发 Range 顺序滑窗直灌 32MB 环形缓冲
            if src_drive != CloudDriveKind::Computer && src_drive != CloudDriveKind::Local {
                if let Ok(mut spec) = crate::fast_transfer::resolve_cloud_download_spec(
                    control_client,
                    base_url,
                    token,
                    &src_full_path,
                    &src_drive,
                )
                .await
                {
                    if spec.exact_size == 0 && hint_size > 0 {
                        spec.exact_size = hint_size;
                    }
                    if spec.exact_size >= crate::fast_transfer::MULTI_RANGE_THRESHOLD_BYTES {
                        let exact_sz = spec.exact_size;
                        let upload_client = build_unlimited_local_upload_client()?;
                        let encoded_dst = format!("/{}", encode_cloud_path_for_url(&dst_full_path));
                        let put_url = format!("{base_url}/api/fs/put");
                        let ring = MemoryRingBuffer::new(DIRECT_STREAM_RING_BYTES);
                        let reader_ring = ring.clone();
                        let err_ring = ring.clone();
                        let up_token = token.to_string();

                        let upload_fut = tokio::spawn(async move {
                            let body_stream =
                                reqwest::Body::wrap_stream(reader_ring.into_reader_stream());
                            let resp = match upload_client
                                .put(&put_url)
                                .header("Authorization", up_token)
                                .header("File-Path", encoded_dst)
                                .header("Content-Type", "application/octet-stream")
                                .header("Content-Length", exact_sz)
                                .header("As-Task", "false")
                                .body(body_stream)
                                .send()
                                .await
                            {
                                Ok(r) => r,
                                Err(e) => {
                                    let msg = format!("目标网盘流式写入中断: {e}");
                                    err_ring.abort_sync(msg.clone());
                                    return Err(msg);
                                }
                            };
                            let json_body: Value = match resp.json().await {
                                Ok(v) => v,
                                Err(e) => {
                                    let msg = format!("解析目标网盘上传结果失败: {e}");
                                    err_ring.abort_sync(msg.clone());
                                    return Err(msg);
                                }
                            };
                            let code = json_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                            if code != 200 {
                                let raw_msg = json_body
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("上传失败");
                                let msg = format!("目标网盘写入失败 ({code}): {raw_msg}");
                                err_ring.abort_sync(msg.clone());
                                return Err(msg);
                            }
                            Ok(())
                        });

                        let cli_r = control_client.clone();
                        let base_r = base_url.to_string();
                        let tok_r = token.to_string();
                        let src_r = src_full_path.clone();
                        let drv_r = src_drive.clone();

                        let cb_pump = on_progress.clone();
                        let pump_res = crate::fast_transfer::pump_direct_spec_to_ring(
                            spec,
                            effective_proxy,
                            &ring,
                            5,
                            cancel_flag,
                            move || {
                                let c = cli_r.clone();
                                let b = base_r.clone();
                                let t = tok_r.clone();
                                let s = src_r.clone();
                                let d = drv_r.clone();
                                async move {
                                    crate::fast_transfer::resolve_cloud_download_spec(
                                        &c, &b, &t, &s, &d,
                                    )
                                    .await
                                }
                            },
                            move |p| {
                                cb_pump(DirectFileProgress {
                                    transferred: p.transferred_bytes,
                                    speed_bps: p.speed_bps,
                                    stage: "streaming",
                                    note: Some(format!("{} 路并发 Range 滑窗流式直传", p.workers)),
                                });
                            },
                        )
                        .await;

                        match pump_res {
                            Ok(pushed) => {
                                ring.finish().await;
                                let up_res = upload_fut
                                    .await
                                    .map_err(|e| format!("上传协程异常终止: {e}"))?;
                                up_res?;
                                on_progress(DirectFileProgress {
                                    transferred: pushed,
                                    speed_bps: 0,
                                    stage: "finalizing",
                                    note: Some("多路并发滑窗流式写入完成".to_string()),
                                });
                                return Ok(pushed);
                            }
                            Err(e) => {
                                ring.abort(e.clone()).await;
                                upload_fut.abort();
                                return Err(e);
                            }
                        }
                    }
                }
            }

            let mut computer_source_opt = None;
            let (dl_resp, queried_size) = if src_drive == CloudDriveKind::Computer {
                let resolved = crate::computer_pull::resolve_computer_or_local_source(
                    control_client,
                    base_url,
                    token,
                    &src_full_path,
                    hint_size,
                )
                .await?;
                let dl_client = reqwest::Client::builder()
                    .no_proxy()
                    .tcp_nodelay(true)
                    .tcp_keepalive(Duration::from_secs(20))
                    .connect_timeout(Duration::from_secs(12))
                    .build()
                    .map_err(|e| format!("创建电脑直连客户端失败: {e}"))?;
                let mut req = dl_client.get(&resolved.download_url);
                if let Some(ref auth) = resolved.auth_header {
                    req = req.header(reqwest::header::AUTHORIZATION, auth);
                }
                let resp = tokio::time::timeout(Duration::from_secs(18), req.send())
                    .await
                    .map_err(|_| "连接电脑下载流响应超时 (18s)".to_string())?
                    .map_err(|e| format!("连接电脑下载流失败: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("电脑端拒绝读取文件: HTTP {}", resp.status()));
                }
                let sz = if resolved.exact_size > 0 {
                    resolved.exact_size
                } else {
                    resp.content_length().unwrap_or(0)
                };
                computer_source_opt = Some(resolved);
                (resp, sz)
            } else {
                open_routed_cloud_source_response(
                    control_client,
                    base_url,
                    token,
                    effective_proxy,
                    &src_full_path,
                    &src_drive,
                )
                .await?
            };

            let exact_size = if queried_size > 0 {
                queried_size
            } else {
                hint_size
            };

            let upload_client = build_unlimited_local_upload_client()?;
            let encoded_dst = format!("/{}", encode_cloud_path_for_url(&dst_full_path));
            let put_url = format!("{base_url}/api/fs/put");

            // 0 字节空文件直接原子写入
            if exact_size == 0 {
                let resp = upload_client
                    .put(&put_url)
                    .header("Authorization", token)
                    .header("File-Path", encoded_dst)
                    .header("Content-Type", "application/octet-stream")
                    .header("Content-Length", 0)
                    .header("As-Task", "false")
                    .body(Vec::<u8>::new())
                    .send()
                    .await
                    .map_err(|e| format!("写入空文件失败: {e}"))?;
                let body: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("解析空文件上传响应失败: {e}"))?;
                let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code != 200 {
                    let msg = body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("上传被拒绝");
                    return Err(format!("目标网盘拒绝写入 ({code}): {msg}"));
                }
                return Ok(0);
            }

            let ring = MemoryRingBuffer::new(DIRECT_STREAM_RING_BYTES);
            let reader_ring = ring.clone();
            let err_ring = ring.clone();
            let up_token = token.to_string();

            let upload_fut = tokio::spawn(async move {
                let body_stream = reqwest::Body::wrap_stream(reader_ring.into_reader_stream());
                let resp = match upload_client
                    .put(&put_url)
                    .header("Authorization", up_token)
                    .header("File-Path", encoded_dst)
                    .header("Content-Type", "application/octet-stream")
                    .header("Content-Length", exact_size)
                    .header("As-Task", "false")
                    .body(body_stream)
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = format!("目标网盘流式写入中断: {e}");
                        err_ring.abort_sync(msg.clone());
                        return Err(msg);
                    }
                };

                let json_body: Value = match resp.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = format!("解析目标网盘上传结果失败: {e}");
                        err_ring.abort_sync(msg.clone());
                        return Err(msg);
                    }
                };
                let code = json_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code != 200 {
                    let raw_msg = json_body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("上传失败");
                    let msg = format!("目标网盘写入失败 ({code}): {raw_msg}");
                    err_ring.abort_sync(msg.clone());
                    return Err(msg);
                }
                Ok(())
            });

            let mut byte_stream = dl_resp.bytes_stream();
            let mut transferred: u64 = 0;
            let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();
            let mut last_cb = Instant::now() - Duration::from_millis(250);
            let mut range_resume_count: usize = 0;
            let read_timeout_secs: u64 = if src_drive == CloudDriveKind::Computer {
                20
            } else {
                45
            };

            loop {
                check_cancelled(Some(cancel_flag))?;

                let next_opt = match tokio::time::timeout(
                    Duration::from_secs(read_timeout_secs),
                    byte_stream.next(),
                )
                .await
                {
                    Ok(opt) => Ok(opt),
                    Err(_) => Err(format!(
                        "读取源数据流超时（{read_timeout_secs} 秒无数据返回）"
                    )),
                };

                let stream_broken_reason: Option<String> = match next_opt {
                    Ok(Some(Ok(chunk))) => {
                        if cancel_flag.load(Ordering::Acquire) {
                            let msg = "任务已被用户取消（源盘文件已安全保留）".to_string();
                            ring.abort(msg.clone()).await;
                            upload_fut.abort();
                            return Err(msg);
                        }

                        let n = chunk.len() as u64;
                        if let Err(push_err) = ring.push(chunk).await {
                            let final_err = if let Ok(Ok(Err(up_err))) =
                                tokio::time::timeout(Duration::from_millis(300), upload_fut).await
                            {
                                up_err
                            } else {
                                push_err
                            };
                            return Err(final_err);
                        }

                        transferred = transferred.saturating_add(n);
                        let bps = speed_meter.record_and_compute(n);
                        if last_cb.elapsed() >= Duration::from_millis(150) {
                            last_cb = Instant::now();
                            let route_note = computer_source_opt
                                .as_ref()
                                .map(|s| s.route_kind.label().to_string());
                            on_progress(DirectFileProgress {
                                transferred,
                                speed_bps: bps,
                                stage: "streaming",
                                note: route_note,
                            });
                        }
                        None
                    }
                    Ok(Some(Err(e))) => Some(format!("读取源网盘数据块中断: {e}")),
                    Ok(None) => {
                        if exact_size > 0 && transferred < exact_size {
                            Some(format!(
                                "源端数据流提前断开：已读 {transferred} B / 预期 {exact_size} B"
                            ))
                        } else {
                            break;
                        }
                    }
                    Err(timeout_msg) => Some(timeout_msg),
                };

                if let Some(reason) = stream_broken_reason {
                    // 电脑源端支持字节级 Range 无感续传：不中断目标云盘 PUT，原地续传剩余字节！
                    let can_range_resume = src_drive == CloudDriveKind::Computer
                        && exact_size > 0
                        && transferred > 0
                        && transferred < exact_size
                        && range_resume_count < 5;

                    if can_range_resume {
                        range_resume_count += 1;
                        on_progress(DirectFileProgress {
                            transferred,
                            speed_bps: 0,
                            stage: "reconnecting",
                            note: Some(format!(
                                "网络抖动 · 断点续传中 ({range_resume_count}/5)"
                            )),
                        });
                        sleep_interruptible((range_resume_count as u64) * 500, Some(cancel_flag))
                            .await?;

                        // 刷新或复用电脑直链，强制新建干净 TCP 连接发 Range 续传
                        let refreshed = crate::computer_pull::resolve_computer_or_local_source(
                            control_client,
                            base_url,
                            token,
                            &src_full_path,
                            exact_size,
                        )
                        .await
                        .ok()
                        .or_else(|| computer_source_opt.clone());

                        if let Some(src_info) = refreshed {
                            let fresh_client = reqwest::Client::builder()
                                .no_proxy()
                                .tcp_nodelay(true)
                                .pool_max_idle_per_host(0)
                                .connect_timeout(Duration::from_secs(12))
                                .build();
                            if let Ok(fc) = fresh_client {
                                let mut rreq = fc
                                    .get(&src_info.download_url)
                                    .header(
                                        reqwest::header::RANGE,
                                        format!("bytes={transferred}-{}", exact_size - 1),
                                    )
                                    .header(reqwest::header::CONNECTION, "close");
                                if let Some(ref auth) = src_info.auth_header {
                                    rreq = rreq.header(reqwest::header::AUTHORIZATION, auth);
                                }
                                if let Ok(Ok(rresp)) =
                                    tokio::time::timeout(Duration::from_secs(18), rreq.send()).await
                                {
                                    let cr_ok = rresp.status().as_u16() == 206
                                        && rresp
                                            .headers()
                                            .get(reqwest::header::CONTENT_RANGE)
                                            .and_then(|v| v.to_str().ok())
                                            .and_then(parse_content_range_start_for_stream)
                                            .map(|s| s == transferred)
                                            .unwrap_or(true);
                                    if cr_ok {
                                        computer_source_opt = Some(src_info);
                                        byte_stream = rresp.bytes_stream();
                                        continue;
                                    }
                                }
                            }
                        }
                    }

                    ring.abort(reason.clone()).await;
                    upload_fut.abort();
                    return Err(reason);
                }
            }

            if exact_size > 0 && transferred != exact_size {
                let msg = format!(
                    "源端数据流提前中断：已读 {transferred} B != 预期 {exact_size} B"
                );
                ring.abort(msg.clone()).await;
                upload_fut.abort();
                return Err(msg);
            }

            ring.finish().await;
            on_progress(DirectFileProgress {
                transferred,
                speed_bps: 0,
                stage: "finalizing",
                note: None,
            });

            // 等待 OpenList 端将缓冲提交给目标网盘（如夸克 OSS 分片合并与 MD5/SHA1 落盘确认），同时持续响应取消
            let mut upload_fut = upload_fut;
            loop {
                if cancel_flag.load(Ordering::Acquire) {
                    upload_fut.abort();
                    return Err("任务已被用户取消（源盘文件已安全保留）".to_string());
                }
                match tokio::time::timeout(Duration::from_millis(250), &mut upload_fut).await {
                    Ok(Ok(Ok(()))) => return Ok(transferred),
                    Ok(Ok(Err(e))) => return Err(e),
                    Ok(Err(je)) => return Err(format!("上传协程异常退出: {je}")),
                    Err(_) => continue,
                }
            }
        }
        .await;

        match attempt_res {
            Ok(sz) => return Ok(sz),
            Err(err) => {
                if cancel_flag.load(Ordering::Acquire) || is_hard_business_rejection(&err) {
                    return Err(format_diagnostic_error(&err));
                }
                last_err = err;
            }
        }
    }

    Err(format_diagnostic_error(&last_err))
}

/// 源/目标云端目录树完整快照（相对路径 -> 字节大小）
#[derive(Debug, Clone, Default)]
pub struct CloudTreeSnapshot {
    /// 所有相对子目录路径（不含根目录自身 `""`）
    pub dirs: BTreeSet<String>,
    /// 所有相对文件路径 -> 精确字节数（size）
    pub files: BTreeMap<String, u64>,
}

impl CloudTreeSnapshot {
    pub fn total_items(&self) -> usize {
        self.dirs.len() + self.files.len()
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.values().copied().sum()
    }
}

/// 删源前双端刷新对账结果报告（不可绕过的安全闸门输出）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyBeforeRemoveReport {
    pub matched: bool,
    pub is_dir: bool,
    pub src_total_items: usize,
    pub dst_total_items: usize,
    pub src_total_files: usize,
    pub dst_total_files: usize,
    pub verified_files: usize,
    pub failed_files: usize,
    pub empty_dst_circuit_break: bool,
    pub mismatch_details: Vec<String>,
    pub summary_message: String,
}

/// 后台异步跨盘 Copy/Move 任务实时快照（推送给前端 TransferBasket 展示真实子文件进度与对账状态）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudCopyJobSnapshot {
    pub job_id: String,
    pub staging_item_id: String,
    pub name: String,
    pub provider: CloudDriveKind,
    pub src_dir: String,
    pub full_path: String,
    pub dst_dir: String,
    pub target_root_path: String,
    pub rename_to: Option<String>,
    pub size: u64,
    pub is_dir: bool,
    pub operation: TransferOperation,
    pub conflict_policy: ConflictPolicy,
    /// "scanning" | "queued" | "running" | "verifying" | "completed" | "skipped" | "failed" | "cancelled"
    pub state: String,
    pub progress: f64,
    #[serde(default)]
    pub speed_bps: u64,
    pub status_text: String,
    pub error: Option<String>,
    pub files_done: usize,
    pub files_total: usize,
    pub files_failed: usize,
    pub verified_files: usize,
    pub source_deleted: bool,
    #[serde(default)]
    pub same_drive_fast_move: bool,
    pub circuit_broken: bool,
    pub mismatch_details: Vec<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone)]
struct CloudCopyJobRuntime {
    snapshot: CloudCopyJobSnapshot,
    cancel_flag: Arc<AtomicBool>,
    last_emit_ms: u64,
}

static CLOUD_COPY_JOBS: OnceLock<Mutex<HashMap<String, CloudCopyJobRuntime>>> = OnceLock::new();

fn job_store() -> &'static Mutex<HashMap<String, CloudCopyJobRuntime>> {
    CLOUD_COPY_JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_terminal_job_state(state: &str) -> bool {
    matches!(state, "completed" | "skipped" | "failed" | "cancelled")
}

/// 带取消检测的可中断短睡眠
async fn sleep_interruptible(total_ms: u64, cancel_flag: Option<&AtomicBool>) -> Result<(), String> {
    let mut remaining = total_ms;
    while remaining > 0 {
        if let Some(flag) = cancel_flag {
            if flag.load(Ordering::Acquire) {
                return Err("任务已被用户取消（源盘文件已安全保留）".to_string());
            }
        }
        let step = remaining.min(60);
        tokio::time::sleep(Duration::from_millis(step)).await;
        remaining = remaining.saturating_sub(step);
    }
    if let Some(flag) = cancel_flag {
        if flag.load(Ordering::Acquire) {
            return Err("任务已被用户取消（源盘文件已安全保留）".to_string());
        }
    }
    Ok(())
}

fn check_cancelled(cancel_flag: Option<&AtomicBool>) -> Result<(), String> {
    if let Some(flag) = cancel_flag {
        if flag.load(Ordering::Acquire) {
            return Err("任务已被用户取消（源盘文件已安全保留）".to_string());
        }
    }
    Ok(())
}

/// 规范化路径并提取 OpenList 的挂载点根路径：
/// - 统一 `/` 开头、去除末尾多余 `/`；
/// - 若存在已缓存挂载点列表，优先按最长挂载前缀匹配（例如同时存在 `/aliyun` 与 `/aliyun/sub` 时命中更长前缀）；
/// - 否则回退提取首段作为挂载点根路径（如 `/aliyun/study` -> `/aliyun`，`/aliyun` -> `/aliyun`）；
/// - 根路径 `/` 或空路径返回 `None`。
pub fn get_mount_root(path: &str, cached_mounts: &[String]) -> Option<String> {
    let norm = normalize_cloud_path(path);
    if norm == "/" {
        return None;
    }

    let mut best_mount: Option<String> = None;
    for raw_mount in cached_mounts {
        let mount = normalize_cloud_path(raw_mount);
        if mount == "/" {
            continue;
        }
        let is_prefix = norm == mount
            || (norm.len() > mount.len()
                && norm.starts_with(&mount)
                && norm.as_bytes().get(mount.len()) == Some(&b'/'));
        if is_prefix {
            let is_longer = best_mount
                .as_ref()
                .map(|cur| mount.len() > cur.len())
                .unwrap_or(true);
            if is_longer {
                best_mount = Some(mount);
            }
        }
    }
    if best_mount.is_some() {
        return best_mount;
    }

    norm.split('/')
        .find(|seg| !seg.is_empty())
        .map(|first| format!("/{first}"))
}

/// 精准“同盘判定”函数：当且仅当 `get_mount_root(src_dir) == get_mount_root(dst_dir)`（且非空）时返回 `true`。
pub fn is_same_drive(src_dir: &str, dst_dir: &str, cached_mounts: &[String]) -> bool {
    match (
        get_mount_root(src_dir, cached_mounts),
        get_mount_root(dst_dir, cached_mounts),
    ) {
        (Some(src_root), Some(dst_root)) => src_root == dst_root,
        _ => false,
    }
}

/// 判断待移动项是否满足同盘原生 `POST /api/fs/move` 条件：
/// 1. `is_same_drive(src_dir, dst_dir)` 为真；
/// 2. 待移动项自身与目标目录归属同一挂载根，且其子树内不包含其他嵌套子挂载点（防跨子挂载误移）。
pub fn is_same_drive_move_eligible(
    src_dir: &str,
    item_full_path: &str,
    dst_dir: &str,
    cached_mounts: &[String],
) -> bool {
    if !is_same_drive(src_dir, dst_dir, cached_mounts) {
        return false;
    }
    let norm_item = normalize_cloud_path(item_full_path);
    if norm_item == "/" {
        return false;
    }
    let item_root = get_mount_root(&norm_item, cached_mounts);
    let dst_root = get_mount_root(dst_dir, cached_mounts);
    if item_root.is_none() || item_root != dst_root {
        return false;
    }
    // 若缓存挂载点中存在位于 `item_full_path` 内部的子挂载点，走跨盘安全链路而非同盘直移
    for raw_mount in cached_mounts {
        let m = normalize_cloud_path(raw_mount);
        if m == "/" {
            continue;
        }
        if m == norm_item
            || (m.len() > norm_item.len()
                && m.starts_with(&norm_item)
                && m.as_bytes().get(norm_item.len()) == Some(&b'/'))
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SameDrivePathCheck {
    Ok,
    SameDir,
    IntoSelfSubdir,
}

fn validate_same_drive_move_paths(
    src_dir: &str,
    item_name: &str,
    is_dir: bool,
    dst_dir: &str,
) -> SameDrivePathCheck {
    let clean_src = normalize_cloud_path(src_dir);
    let clean_dst = normalize_cloud_path(dst_dir);
    if clean_src == clean_dst {
        return SameDrivePathCheck::SameDir;
    }
    if is_dir {
        let full_path = join_cloud_path(&clean_src, item_name);
        if clean_dst == full_path || clean_dst.starts_with(&format!("{full_path}/")) {
            return SameDrivePathCheck::IntoSelfSubdir;
        }
    }
    SameDrivePathCheck::Ok
}

fn format_fast_move_elapsed(elapsed: Duration) -> String {
    let ms = elapsed.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", elapsed.as_secs_f64())
    }
}

/// 获取当前已缓存的 OpenList 挂载点列表；若尚未热身则带 3 秒短超时静默刷新一次（绝不阻塞或报错）
async fn resolve_mount_paths_for_routing(transfer_engine: &Arc<TransferEngine>) -> Vec<String> {
    let cached = cached_mount_paths();
    if !cached.is_empty() {
        return cached;
    }
    let mgr_arc = transfer_engine.ol_manager_arc();
    let creds = tokio::time::timeout(Duration::from_secs(2), async {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await
    })
    .await;
    if let Ok(Ok((client, base_url, token))) = creds {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            list_mounted_drives(&client, &base_url, &token),
        )
        .await;
    }
    cached_mount_paths()
}

fn push_detail_capped(details: &mut Vec<String>, msg: String) {
    if details.len() < MAX_MISMATCH_DETAILS {
        details.push(msg);
    }
}

/// 拆分云端完整路径为 `(挂载前缀, 挂载内相对路径)`，用于精准匹配 OpenList 后台复制任务名
fn split_mount_and_subpath(full_path: &str) -> (String, String) {
    let norm = normalize_cloud_path(full_path);
    let mut parts = norm.split('/').filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return (String::new(), "/".to_string());
    };
    let mount = format!("/{first}");
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        (mount, "/".to_string())
    } else {
        (mount, format!("/{}", rest.join("/")))
    }
}

/// 判断 OpenList `/api/admin/task/copy/undone` 中的某条任务是否归属当前 `(src_root, dst_root)` 子树
pub fn openlist_task_belongs_to_subtree(task_name: &str, src_root: &str, dst_root: &str) -> bool {
    let norm_src = normalize_cloud_path(src_root);
    let norm_dst = normalize_cloud_path(dst_root);
    let (src_mount, src_sub) = split_mount_and_subpath(&norm_src);
    let (dst_mount, dst_sub) = split_mount_and_subpath(&norm_dst);

    let src_match = task_name.contains(&norm_src)
        || (!src_mount.is_empty()
            && src_sub != "/"
            && task_name.contains(&src_mount)
            && task_name.contains(&src_sub));
    if !src_match {
        return false;
    }

    let dst_parent = norm_dst
        .rsplit_once('/')
        .map(|(p, _)| if p.is_empty() { "/" } else { p })
        .unwrap_or("/");
    let (_, dst_parent_sub) = split_mount_and_subpath(dst_parent);

    let dst_match = task_name.contains(&norm_dst)
        || (!dst_mount.is_empty()
            && dst_sub != "/"
            && task_name.contains(&dst_mount)
            && task_name.contains(&dst_sub))
        || (!dst_mount.is_empty()
            && dst_parent_sub != "/"
            && task_name.contains(&dst_mount)
            && task_name.contains(&dst_parent_sub));

    dst_match
}

/// 纯函数：递归文件夹双端树 1:1 严格对账（空目录熔断 + 全层级目录校验 + 文件总数一致 + 逐文件字节级校验）
pub fn compare_cloud_trees(
    src: &CloudTreeSnapshot,
    dst: &CloudTreeSnapshot,
) -> VerifyBeforeRemoveReport {
    let src_total_items = src.total_items();
    let dst_total_items = dst.total_items();

    // 保命底线 1：空目录红色熔断保护
    if src_total_items > 0 && dst_total_items == 0 {
        return VerifyBeforeRemoveReport {
            matched: false,
            is_dir: true,
            src_total_items,
            dst_total_items: 0,
            src_total_files: src.files.len(),
            dst_total_files: 0,
            verified_files: 0,
            failed_files: src.files.len().max(src.dirs.len()),
            empty_dst_circuit_break: true,
            mismatch_details: vec![format!(
                "源文件夹含 {} 个文件、{} 个子目录，强制刷新后的目标文件夹为空（0 项）",
                src.files.len(),
                src.dirs.len()
            )],
            summary_message: "安全拦截：目标文件夹为空，传输未真正落盘，已保留源盘原文件！"
                .to_string(),
        };
    }

    let mut mismatch_details: Vec<String> = Vec::new();
    let mut missing_dirs: usize = 0;

    // 校验所有层级的相对子目录是否 100% 存在
    for rel_dir in &src.dirs {
        if !dst.dirs.contains(rel_dir) {
            missing_dirs += 1;
            push_detail_capped(&mut mismatch_details, format!("缺失子目录: {rel_dir}"));
        }
    }

    // 校验所有层级的每一个相对文件是否 100% 存在且字节数（size）分毫不差
    let mut verified_files: usize = 0;
    let mut failed_files: usize = 0;

    for (rel_path, &src_size) in &src.files {
        match dst.files.get(rel_path) {
            None => {
                failed_files += 1;
                push_detail_capped(
                    &mut mismatch_details,
                    format!("缺失文件: {rel_path} (源 {src_size} B)"),
                );
            }
            Some(&dst_size) => {
                if src_size > 0 && dst_size == 0 {
                    failed_files += 1;
                    push_detail_capped(
                        &mut mismatch_details,
                        format!("空文件异常(0B): {rel_path} (源 {src_size} B != 目标 0 B)"),
                    );
                } else if dst_size != src_size {
                    failed_files += 1;
                    push_detail_capped(
                        &mut mismatch_details,
                        format!(
                            "大小不一致: {rel_path} (源 {src_size} B != 目标 {dst_size} B)"
                        ),
                    );
                } else {
                    verified_files += 1;
                }
            }
        }
    }

    let file_count_equal = dst.files.len() == src.files.len();
    if !file_count_equal {
        push_detail_capped(
            &mut mismatch_details,
            format!(
                "文件总数不一致: 源 {} 个 != 目标 {} 个",
                src.files.len(),
                dst.files.len()
            ),
        );
    }

    let matched = failed_files == 0 && missing_dirs == 0 && file_count_equal;
    let effective_failed = if matched {
        0
    } else if failed_files > 0 {
        failed_files
    } else if missing_dirs > 0 {
        missing_dirs
    } else {
        dst.files.len().abs_diff(src.files.len()).max(1)
    };

    let summary_message = if matched {
        if src.files.is_empty() && src.dirs.is_empty() {
            "空文件夹双端刷新校验通过".to_string()
        } else {
            format!(
                "双端刷新对账 100% 通过（{} / {} 个文件字节数完全一致）",
                verified_files,
                src.files.len()
            )
        }
    } else if src.files.is_empty() && missing_dirs > 0 {
        format!(
            "共 {} 个子目录，其中 {} 个未校验通过，已安全保留源文件夹",
            src.dirs.len(),
            missing_dirs
        )
    } else {
        format!(
            "共 {} 个文件，其中 {} 个未校验通过，已安全保留源文件夹",
            src.files.len(),
            effective_failed
        )
    };

    VerifyBeforeRemoveReport {
        matched,
        is_dir: true,
        src_total_items,
        dst_total_items,
        src_total_files: src.files.len(),
        dst_total_files: dst.files.len(),
        verified_files,
        failed_files: effective_failed,
        empty_dst_circuit_break: false,
        mismatch_details,
        summary_message,
    }
}

/// 纯函数：单文件双端 1:1 严格字节级对账
pub fn compare_single_file(
    item_name: &str,
    src_size: u64,
    dst_entry: Option<(bool, u64)>, // (is_dir, size)
) -> VerifyBeforeRemoveReport {
    match dst_entry {
        None => VerifyBeforeRemoveReport {
            matched: false,
            is_dir: false,
            src_total_items: 1,
            dst_total_items: 0,
            src_total_files: 1,
            dst_total_files: 0,
            verified_files: 0,
            failed_files: 1,
            empty_dst_circuit_break: true,
            mismatch_details: vec![format!("目标目录刷新后未找到文件: {item_name}")],
            summary_message: format!(
                "安全拦截：目标文件「{item_name}」不存在，未真正落盘，已保留源盘原文件！"
            ),
        },
        Some((true, _)) => VerifyBeforeRemoveReport {
            matched: false,
            is_dir: false,
            src_total_items: 1,
            dst_total_items: 1,
            src_total_files: 1,
            dst_total_files: 0,
            verified_files: 0,
            failed_files: 1,
            empty_dst_circuit_break: false,
            mismatch_details: vec![format!("目标路径「{item_name}」为文件夹而非文件")],
            summary_message: format!(
                "安全拦截：目标路径「{item_name}」类型不匹配（为文件夹），已保留源盘原文件！"
            ),
        },
        Some((false, dst_size)) => {
            if src_size > 0 && dst_size == 0 {
                VerifyBeforeRemoveReport {
                    matched: false,
                    is_dir: false,
                    src_total_items: 1,
                    dst_total_items: 1,
                    src_total_files: 1,
                    dst_total_files: 1,
                    verified_files: 0,
                    failed_files: 1,
                    empty_dst_circuit_break: false,
                    mismatch_details: vec![format!(
                        "{item_name}: 源 {src_size} B != 目标 0 B"
                    )],
                    summary_message: format!(
                        "安全拦截：目标文件「{item_name}」为 0 字节（源 {src_size} B），已保留源盘原文件！"
                    ),
                }
            } else if dst_size != src_size {
                VerifyBeforeRemoveReport {
                    matched: false,
                    is_dir: false,
                    src_total_items: 1,
                    dst_total_items: 1,
                    src_total_files: 1,
                    dst_total_files: 1,
                    verified_files: 0,
                    failed_files: 1,
                    empty_dst_circuit_break: false,
                    mismatch_details: vec![format!(
                        "{item_name}: 源 {src_size} B != 目标 {dst_size} B"
                    )],
                    summary_message: format!(
                        "共 1 个文件，其中 1 个未校验通过（目标 {dst_size} B != 源 {src_size} B），已安全保留源文件"
                    ),
                }
            } else {
                VerifyBeforeRemoveReport {
                    matched: true,
                    is_dir: false,
                    src_total_items: 1,
                    dst_total_items: 1,
                    src_total_files: 1,
                    dst_total_files: 1,
                    verified_files: 1,
                    failed_files: 0,
                    empty_dst_circuit_break: false,
                    mismatch_details: Vec::new(),
                    summary_message: format!(
                        "单文件双端刷新对账通过（{dst_size} B 完全一致）"
                    ),
                }
            }
        }
    }
}

/// 带短暂退避重试的强制刷新目录列举（绝不静默跳过任何一层目录）
async fn list_directory_refresh_strict(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    dir_path: &str,
    cancel_flag: Option<&AtomicBool>,
) -> Result<crate::fs_ops::FsListResponse, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        check_cancelled(cancel_flag)?;
        match list_directory(client, base_url, token, dir_path, true).await {
            Ok(res) => return Ok(res),
            Err(e) => {
                last_err = e;
                if attempt < 2 {
                    sleep_interruptible(800, cancel_flag).await?;
                }
            }
        }
    }
    Err(format!("强制刷新读取目录「{dir_path}」失败: {last_err}"))
}

/// 按层（BFS）异步严格扫描云端目录树：
/// - 强制传入 `refresh: true` 绕过 OpenList 本地缓存，直读远端真实目录列表；
/// - 层级间严格 300ms 节流（保护阿里/夸克不触发风控）+ 随时响应取消；
/// - 任何一层目录列举失败立即返回 `Err`，绝不吞错漏文件。
pub async fn scan_cloud_tree_strict<F>(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    root_dir: &str,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<CloudTreeSnapshot, String>
where
    F: FnMut(usize, usize),
{
    let clean_root = validate_mounted_cloud_dir(root_dir)?;
    let mut snapshot = CloudTreeSnapshot::default();
    let mut queue: VecDeque<(String, String, usize)> = VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();

    queue.push_back((clean_root.clone(), String::new(), 0));
    visited.insert(clean_root);

    let mut listed_dirs = 0usize;
    while let Some((abs_dir, rel_dir, depth)) = queue.pop_front() {
        check_cancelled(cancel_flag)?;
        if depth > MAX_TREE_DEPTH {
            return Err(format!(
                "目录「{abs_dir}」层级超过安全上限 ({MAX_TREE_DEPTH} 层)，已中止防死循环"
            ));
        }

        if listed_dirs > 0 {
            sleep_interruptible(DIR_OP_THROTTLE_MS, cancel_flag).await?;
        }
        listed_dirs += 1;

        let listing =
            list_directory_refresh_strict(client, base_url, token, &abs_dir, cancel_flag).await?;

        for entry in listing.items {
            let child_rel = if rel_dir.is_empty() {
                entry.name.clone()
            } else {
                format!("{rel_dir}/{}", entry.name)
            };
            let child_abs = join_cloud_path(&abs_dir, &entry.name);

            if entry.is_dir {
                snapshot.dirs.insert(child_rel.clone());
                if visited.insert(child_abs.clone()) {
                    queue.push_back((child_abs, child_rel, depth + 1));
                }
            } else {
                snapshot.files.insert(child_rel, entry.size);
            }
        }

        on_progress(snapshot.files.len(), snapshot.dirs.len());
    }

    Ok(snapshot)
}

/// 幂等确保目标云端目录存在（新建目录，若已存在则刷新验证目录可读）
async fn ensure_cloud_dir_exists(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    dir_path: &str,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(), String> {
    check_cancelled(cancel_flag)?;
    match make_directory(client, base_url, token, dir_path).await {
        Ok(()) => Ok(()),
        Err(mk_err) => {
            let lower = mk_err.to_ascii_lowercase();
            let maybe_exists = lower.contains("exist")
                || lower.contains("already")
                || lower.contains("duplicate")
                || mk_err.contains("已存在")
                || mk_err.contains("同名")
                || mk_err.contains("重复");
            if maybe_exists {
                // 确认它确实是一个可读目录
                if list_directory(client, base_url, token, dir_path, true)
                    .await
                    .is_ok()
                {
                    return Ok(());
                }
            }
            // 再做一次兜底验证（部分网盘重复建目录返回通用 500）
            if list_directory(client, base_url, token, dir_path, true)
                .await
                .is_ok()
            {
                return Ok(());
            }
            Err(mk_err)
        }
    }
}

/// 核心双端落盘对账函数 `verifyTargetMatchesSource(src, dst)`：
/// 1. 强制检查 OpenList `/api/admin/task/copy/undone` 无属于当前路径的残留未完成任务；
/// 2. 所有目录读取强制传入 `refresh: true` 绕过缓存直查远端网盘；
/// 3. 文件夹严格执行空目录熔断 + 全层级目录比对 + 文件总数一致 + 逐文件字节级 1:1 比对；
/// 4. 单文件严格执行存在性 + 类型 + 非 0 字节 + 精确 `size` 1:1 比对。
pub async fn verify_target_matches_source(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_dir: &str,
    item_name: &str,
    dst_dir: &str,
    final_name: &str,
    is_dir: bool,
    cancel_flag: Option<&AtomicBool>,
) -> Result<VerifyBeforeRemoveReport, String> {
    let clean_src_dir = validate_mounted_cloud_dir(src_dir)?;
    let clean_dst_dir = validate_mounted_cloud_dir(dst_dir)?;
    let src_full = join_cloud_path(&clean_src_dir, item_name);
    let dst_full = join_cloud_path(&clean_dst_dir, final_name);

    // 1. 先检查 OpenList 未完成复制队列，若还有派生子任务正在运行/排队，立即拒绝放行删源！
    if let Ok((undone, _)) = fetch_openlist_copy_tasks(client, base_url, token).await {
        let active_derived: Vec<String> = undone
            .iter()
            .filter(|t| openlist_task_belongs_to_subtree(&t.name, &src_full, &dst_full))
            .map(|t| format!("{} ({})", t.name, t.normalized_state))
            .collect();
        if !active_derived.is_empty() {
            return Ok(VerifyBeforeRemoveReport {
                matched: false,
                is_dir,
                src_total_items: 0,
                dst_total_items: 0,
                src_total_files: 0,
                dst_total_files: 0,
                verified_files: 0,
                failed_files: active_derived.len(),
                empty_dst_circuit_break: false,
                mismatch_details: active_derived.into_iter().take(MAX_MISMATCH_DETAILS).collect(),
                summary_message:
                    "安全拦截：OpenList 后台仍有未完成的跨盘子任务在队列中，已禁止删除源盘原文件！"
                        .to_string(),
            });
        }
    }

    if !is_dir {
        // 2A. 单文件双端强制刷新对账（refresh: true）
        let src_listing =
            list_directory_refresh_strict(client, base_url, token, &clean_src_dir, cancel_flag)
                .await?;
        let Some(src_entry) = src_listing
            .items
            .iter()
            .find(|e| e.name == item_name && !e.is_dir)
        else {
            return Err(format!(
                "对账中止：在源目录刷新列表后未定位到源文件「{src_full}」，已禁止删除操作"
            ));
        };

        let dst_listing =
            list_directory_refresh_strict(client, base_url, token, &clean_dst_dir, cancel_flag)
                .await?;
        let dst_entry_meta = dst_listing
            .items
            .iter()
            .find(|e| e.name == final_name)
            .map(|e| (e.is_dir, e.size));

        return Ok(compare_single_file(final_name, src_entry.size, dst_entry_meta));
    }

    // 2B. 文件夹双端强制刷新递归树 1:1 对账（refresh: true）
    let src_tree = scan_cloud_tree_strict(
        client,
        base_url,
        token,
        &src_full,
        cancel_flag,
        |_, _| {},
    )
    .await?;

    // 先强制刷新目标父目录确认目标文件夹确实存在
    let dst_parent_listing =
        list_directory_refresh_strict(client, base_url, token, &clean_dst_dir, cancel_flag)
            .await?;
    let dst_root_exists_as_dir = dst_parent_listing
        .items
        .iter()
        .any(|e| e.name == final_name && e.is_dir);

    if !dst_root_exists_as_dir {
        let src_total_items = src_tree.total_items();
        return Ok(VerifyBeforeRemoveReport {
            matched: false,
            is_dir: true,
            src_total_items,
            dst_total_items: 0,
            src_total_files: src_tree.files.len(),
            dst_total_files: 0,
            verified_files: 0,
            failed_files: src_tree.files.len().max(1),
            empty_dst_circuit_break: true,
            mismatch_details: vec![format!("目标目录刷新后不存在文件夹「{dst_full}」")],
            summary_message:
                "安全拦截：目标文件夹不存在或为空，传输未真正落盘，已保留源盘原文件！".to_string(),
        });
    }

    let dst_tree = scan_cloud_tree_strict(
        client,
        base_url,
        token,
        &dst_full,
        cancel_flag,
        |_, _| {},
    )
    .await?;

    Ok(compare_cloud_trees(&src_tree, &dst_tree))
}

/// 不可绕过的保命底线：`verifyBeforeRemove`
/// - 执行强制 `refresh: true` 双端对账；
/// - 若首次存在短暂云盘最终一致性差异，只读等待 1500ms 后自动再做 1 次 `refresh: true` 复核；
/// - 仍不通过则明确返回未通过报告，调用方绝对禁止调用 `/api/fs/remove`！
pub async fn verify_before_remove(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_dir: &str,
    item_name: &str,
    dst_dir: &str,
    final_name: &str,
    is_dir: bool,
    cancel_flag: Option<&AtomicBool>,
) -> Result<VerifyBeforeRemoveReport, String> {
    let first = verify_target_matches_source(
        client,
        base_url,
        token,
        src_dir,
        item_name,
        dst_dir,
        final_name,
        is_dir,
        cancel_flag,
    )
    .await?;

    if first.matched {
        return Ok(first);
    }

    // 针对云盘刚落盘 1 秒内可能存在的远端列表短暂延迟，只读等待 1500ms 后强制刷新复核一次
    sleep_interruptible(1500, cancel_flag).await?;

    verify_target_matches_source(
        client,
        base_url,
        token,
        src_dir,
        item_name,
        dst_dir,
        final_name,
        is_dir,
        cancel_flag,
    )
    .await
}

/// 唯一合法的跨盘 Move 删源闸门：
/// 内部强制执行 `verify_before_remove`，校验不通过绝对不会调用 `/api/fs/remove`！
pub async fn safe_remove_source_after_verify(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_dir: &str,
    item_name: &str,
    dst_dir: &str,
    final_name: &str,
    is_dir: bool,
    operation: TransferOperation,
    cancel_flag: Option<&AtomicBool>,
) -> Result<(VerifyBeforeRemoveReport, bool), String> {
    let report = verify_before_remove(
        client,
        base_url,
        token,
        src_dir,
        item_name,
        dst_dir,
        final_name,
        is_dir,
        cancel_flag,
    )
    .await?;

    // 绝对红线：任何对账失败 / 空目录熔断 / 未校验文件 > 0，严禁调用 remove_entries！
    if !report.matched || report.empty_dst_circuit_break || report.failed_files > 0 {
        return Ok((report, false));
    }

    if operation != TransferOperation::Move {
        return Ok((report, false));
    }

    // 删源前最后一次取消闸门：一旦任务已取消，绝对不触发任何 /api/fs/remove！
    check_cancelled(cancel_flag)?;

    let clean_src_dir = validate_mounted_cloud_dir(src_dir)?;
    remove_entries(client, base_url, token, &clean_src_dir, vec![item_name.to_string()])
        .await
        .map_err(|e| {
            format!(
                "目标端对账 100% 通过，但删除源盘「{item_name}」失败（目标端文件完整）: {e}"
            )
        })?;

    Ok((report, true))
}

// ============================================================================
// 非阻塞后台异步跨盘 Copy/Move 协程调度器（显式目录树同步 + 真实子文件进度 + 断点/仅重试未完成项）
// ============================================================================

async fn update_job_and_emit<F>(
    job_id: &str,
    app: Option<&AppHandle>,
    force_emit: bool,
    updater: F,
) -> Option<CloudCopyJobSnapshot>
where
    F: FnOnce(&mut CloudCopyJobSnapshot),
{
    let now = now_unix_ms();
    let mut emit_payload: Option<CloudCopyJobSnapshot> = None;

    {
        let mut guard = job_store().lock().await;
        if let Some(rt) = guard.get_mut(job_id) {
            updater(&mut rt.snapshot);
            if force_emit || now.saturating_sub(rt.last_emit_ms) >= 140 {
                rt.last_emit_ms = now;
                emit_payload = Some(rt.snapshot.clone());
            }
        }
    }

    if let (Some(handle), Some(snap)) = (app, &emit_payload) {
        let _ = handle.emit("cloud-copy-job-updated", snap);
    }
    emit_payload
}

/// 检查 OpenList 返回的任务快照是否明确成功（必须 `state === 2` 且 `error === ""`）
fn is_openlist_task_explicit_succeeded(snap: &OpenListCopyTaskSnapshot) -> bool {
    snap.error.trim().is_empty()
        && (snap.state_num == Some(2)
            || (snap.state_num.is_none() && snap.in_done && snap.normalized_state == "completed"))
}

/// 检查 OpenList 返回的任务快照是否明确失败
fn is_openlist_task_explicit_failed(snap: &OpenListCopyTaskSnapshot) -> bool {
    !snap.error.trim().is_empty()
        || matches!(snap.state_num, Some(3 | 4 | 6))
        || snap.normalized_state == "failed"
}

/// 提交一批同目录的**单个子文件** `POST /api/fs/copy` 并等待本批次全部子文件任务终结（绝不提交顶层文件夹！）
#[allow(clippy::too_many_arguments)]
async fn submit_and_wait_file_batch(
    job_id: &str,
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_sub_dir: &str,
    dst_sub_dir: &str,
    batch_files: &[(String, String, u64)], // (rel_path, file_name, size)
    base_done_files: usize,
    total_files: usize,
    base_done_bytes: u64,
    total_bytes: u64,
    cancel_flag: &AtomicBool,
    app: Option<&AppHandle>,
) -> Result<(usize, u64, Vec<(String, String)>, bool), String> {
    check_cancelled(Some(cancel_flag))?;

    let before_ids: HashSet<String> = match tokio::time::timeout(
        Duration::from_secs(8),
        fetch_openlist_copy_tasks(client, base_url, token),
    )
    .await
    {
        Ok(Ok((u, d))) => u.into_iter().chain(d.into_iter()).map(|t| t.id).collect(),
        _ => HashSet::new(),
    };

    let names: Vec<String> = batch_files.iter().map(|(_, n, _)| n.clone()).collect();
    let copy_resp = client
        .post(format!("{base_url}/api/fs/copy"))
        .header("Authorization", token)
        .json(&json!({
            "src_dir": src_sub_dir,
            "dst_dir": dst_sub_dir,
            "names": names,
        }))
        .send()
        .await
        .map_err(|e| format!("提交子文件 /api/fs/copy 请求失败: {e}"))?;

    let body: Value = copy_resp
        .json()
        .await
        .map_err(|e| format!("解析子文件 /api/fs/copy 响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let raw_msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("OpenList 拒绝创建跨盘复制任务");
        let diag = format_diagnostic_error(raw_msg);
        let hard_stop = is_hard_business_rejection(raw_msg);
        let failed = batch_files
            .iter()
            .map(|(rel, _, _)| (rel.clone(), diag.clone()))
            .collect();
        return Ok((0, 0, failed, hard_stop));
    }

    let tasks_arr = body
        .pointer("/data/tasks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    struct PendingFileTrack {
        rel_path: String,
        file_name: String,
        size: u64,
        task_id: Option<String>,
        progress: f64,
        unmatched_polls: u32,
        settled: bool,
        succeeded: bool,
        error: Option<String>,
    }

    let mut tracks: Vec<PendingFileTrack> = batch_files
        .iter()
        .enumerate()
        .map(|(idx, (rel, name, sz))| {
            let tid = tasks_arr
                .get(idx)
                .and_then(|t_val| {
                    t_val.get("id").and_then(|v| {
                        v.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                })
                .filter(|s| !s.is_empty());
            PendingFileTrack {
                rel_path: rel.clone(),
                file_name: name.clone(),
                size: *sz,
                task_id: tid,
                progress: 0.0,
                unmatched_polls: 0,
                settled: false,
                succeeded: false,
                error: None,
            }
        })
        .collect();

    let mut hard_stop = false;
    let mut poll_errors = 0u32;

    loop {
        if cancel_flag.load(Ordering::Acquire) {
            let pending_ids: Vec<String> = tracks
                .iter()
                .filter(|t| !t.settled)
                .filter_map(|t| t.task_id.clone())
                .collect();
            cancel_openlist_copy_tasks(client, base_url, token, &pending_ids).await;
            return Err("任务已被用户取消（源盘文件已安全保留）".to_string());
        }

        if tracks.iter().all(|t| t.settled) {
            break;
        }

        if let Err(cancel_err) = sleep_interruptible(COPY_POLL_INTERVAL_MS, Some(cancel_flag)).await {
            let pending_ids: Vec<String> = tracks
                .iter()
                .filter(|t| !t.settled)
                .filter_map(|t| t.task_id.clone())
                .collect();
            cancel_openlist_copy_tasks(client, base_url, token, &pending_ids).await;
            return Err(cancel_err);
        }

        let (undone, done) = match fetch_openlist_copy_tasks(client, base_url, token).await {
            Ok(pair) => {
                poll_errors = 0;
                pair
            }
            Err(e) => {
                poll_errors += 1;
                if poll_errors >= 8 {
                    for tr in &mut tracks {
                        if !tr.settled {
                            tr.settled = true;
                            tr.succeeded = false;
                            tr.error = Some(format!("连续轮询 OpenList 任务队列失败: {e}"));
                        }
                    }
                    break;
                }
                continue;
            }
        };

        let mut by_id: HashMap<String, &OpenListCopyTaskSnapshot> = HashMap::new();
        for t in undone.iter().chain(done.iter()) {
            by_id.insert(t.id.clone(), t);
        }

        let mut claimed_ids: HashSet<String> = tracks
            .iter()
            .filter_map(|t| t.task_id.clone())
            .collect();

        // 为未返回 task_id 的文件匹配新创建的 OpenList 任务
        for tr in &mut tracks {
            if tr.settled || tr.task_id.is_some() {
                continue;
            }
            if let Some(found) = undone.iter().chain(done.iter()).find(|t| {
                !before_ids.contains(&t.id)
                    && !claimed_ids.contains(&t.id)
                    && task_name_matches_item(&t.name, src_sub_dir, &tr.file_name, dst_sub_dir)
            }) {
                tr.task_id = Some(found.id.clone());
                claimed_ids.insert(found.id.clone());
            }
        }

        // 检查各子文件状态
        let mut need_dst_refresh_check = false;
        for tr in &mut tracks {
            if tr.settled {
                continue;
            }
            let matched = tr.task_id.as_deref().and_then(|id| by_id.get(id).copied());
            match matched {
                Some(snap) => {
                    tr.unmatched_polls = 0;
                    if is_openlist_task_explicit_succeeded(snap) {
                        tr.settled = true;
                        tr.succeeded = true;
                        tr.progress = 100.0;
                    } else if is_openlist_task_explicit_failed(snap) {
                        let raw = if snap.error.trim().is_empty() {
                            snap.status_text.clone()
                        } else {
                            snap.error.clone()
                        };
                        if is_hard_business_rejection(&raw) {
                            hard_stop = true;
                        }
                        tr.settled = true;
                        tr.succeeded = false;
                        tr.error = Some(format_diagnostic_error(&raw));
                    } else {
                        tr.progress = snap.progress.clamp(0.0, 99.0);
                    }
                }
                None => {
                    tr.unmatched_polls += 1;
                    if tr.unmatched_polls >= 4 {
                        need_dst_refresh_check = true;
                    }
                }
            }
        }

        // 若有同盘秒传或 done 列表未命中的子文件，强制刷新目标子目录按字节数精确核查！
        if need_dst_refresh_check {
            if let Ok(dst_listing) = list_directory(client, base_url, token, dst_sub_dir, true).await
            {
                let dst_map: HashMap<String, (bool, u64)> = dst_listing
                    .items
                    .into_iter()
                    .map(|e| (e.name, (e.is_dir, e.size)))
                    .collect();

                for tr in &mut tracks {
                    if tr.settled || tr.unmatched_polls < 4 {
                        continue;
                    }
                    if let Some(&(is_d, dst_sz)) = dst_map.get(&tr.file_name) {
                        if !is_d && dst_sz == tr.size && (tr.size == 0 || dst_sz > 0) {
                            tr.settled = true;
                            tr.succeeded = true;
                            tr.progress = 100.0;
                            continue;
                        }
                    }
                    if tr.unmatched_polls >= 10 {
                        tr.settled = true;
                        tr.succeeded = false;
                        tr.error = Some(format!(
                            "未在 OpenList 队列或目标目录确认「{}」完整落盘",
                            tr.file_name
                        ));
                    }
                }
            }
        }

        // 计算聚合进度并推送 UI
        let batch_done_files = tracks.iter().filter(|t| t.settled && t.succeeded).count();
        let current_done_files = base_done_files + batch_done_files;

        let batch_progress_bytes: f64 = tracks
            .iter()
            .map(|t| {
                let weight = t.size.max(1) as f64;
                if t.settled && t.succeeded {
                    weight
                } else if t.settled {
                    0.0
                } else {
                    weight * (t.progress / 100.0)
                }
            })
            .sum();

        let pct = if total_bytes > 0 {
            (((base_done_bytes as f64) + batch_progress_bytes) / (total_bytes as f64) * 100.0)
                .clamp(1.0, 99.0)
        } else if total_files > 0 {
            let batch_frac: f64 = tracks
                .iter()
                .map(|t| {
                    if t.settled && t.succeeded {
                        1.0
                    } else if t.settled {
                        0.0
                    } else {
                        t.progress / 100.0
                    }
                })
                .sum();
            (((base_done_files as f64) + batch_frac) / (total_files as f64) * 100.0)
                .clamp(1.0, 99.0)
        } else {
            99.0
        };

        let active_label = tracks
            .iter()
            .find(|t| !t.settled)
            .map(|t| format!("{} ({:.0}%)", t.file_name, t.progress))
            .unwrap_or_default();

        update_job_and_emit(job_id, app, false, |s| {
            s.state = "running".to_string();
            s.files_done = current_done_files;
            s.files_total = total_files;
            s.progress = pct;
            s.status_text = if active_label.is_empty() {
                format!("已完成 {current_done_files} / 共 {total_files} 个文件")
            } else {
                format!(
                    "已完成 {current_done_files} / 共 {total_files} 个文件 · {active_label}"
                )
            };
        })
        .await;
    }

    let mut ok_count = 0usize;
    let mut ok_bytes = 0u64;
    let mut failures: Vec<(String, String)> = Vec::new();
    let mut stale_ids_to_cancel: Vec<String> = Vec::new();
    for tr in tracks {
        if tr.succeeded {
            ok_count += 1;
            ok_bytes = ok_bytes.saturating_add(tr.size);
        } else {
            if let Some(tid) = tr.task_id {
                stale_ids_to_cancel.push(tid);
            }
            failures.push((
                tr.rel_path,
                tr.error
                    .unwrap_or_else(|| "OpenList 子文件复制任务未完成".to_string()),
            ));
        }
    }
    if !stale_ids_to_cancel.is_empty() {
        cancel_openlist_copy_tasks(client, base_url, token, &stale_ids_to_cancel).await;
    }

    Ok((ok_count, ok_bytes, failures, hard_stop))
}

/// 对同一目录下的多个子文件并发执行 Rust 干净直连流式 / 电脑分块直写复制（受单任务并发上限 + 全局信号量双重保护，杜绝多文件夹踩踏限流）
#[allow(clippy::too_many_arguments)]
async fn run_direct_stream_file_list(
    job_id: &str,
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    effective_proxy: Option<&str>,
    src_sub_dir: &str,
    dst_sub_dir: &str,
    files: &[(String, String, u64)], // (rel_path, file_name, size)
    dst_name_override: Option<&str>,
    worker_conc: usize,
    base_done_files: usize,
    total_files: usize,
    base_done_bytes: u64,
    total_bytes: u64,
    cancel_flag: &Arc<AtomicBool>,
    app: Option<&AppHandle>,
) -> Result<(usize, u64, Vec<(String, String)>, bool), String> {
    check_cancelled(Some(cancel_flag))?;
    if files.is_empty() {
        return Ok((0, 0, Vec::new(), false));
    }

    struct LiveProgressState {
        done_files: usize,
        done_bytes: u64,
        in_flight: HashMap<String, (String, u64, u64, u64, &'static str, Option<String>)>, // rel -> (fname, transferred, size, bps, stage, note)
        last_emit: Instant,
    }

    let state = Arc::new(std::sync::Mutex::new(LiveProgressState {
        done_files: 0,
        done_bytes: 0,
        in_flight: HashMap::new(),
        last_emit: Instant::now() - Duration::from_secs(1),
    }));

    let dst_is_local = CloudDriveKind::from_driver_or_path("", dst_sub_dir) == CloudDriveKind::Local;
    let eff_conc = if dst_is_local {
        worker_conc.clamp(2, 12)
    } else {
        worker_conc.clamp(2, 6)
    };
    let override_owned = dst_name_override.map(|s| s.to_string());
    let results: Vec<(String, u64, Result<u64, String>)> = futures_util::stream::iter(files.iter().cloned())
        .map(|(rel_path, file_name, hint_size)| {
            let client_c = control_client.clone();
            let base_c = base_url.to_string();
            let tok_c = token.to_string();
            let px_c = effective_proxy.map(|s| s.to_string());
            let src_dir_c = src_sub_dir.to_string();
            let dst_dir_c = dst_sub_dir.to_string();
            let dst_name_c = override_owned
                .clone()
                .filter(|_| files.len() == 1)
                .unwrap_or_else(|| file_name.clone());
            let cancel_c = cancel_flag.clone();
            let state_c = state.clone();
            let job_id_c = job_id.to_string();
            let app_c = app.cloned();

            async move {
                if cancel_c.load(Ordering::Acquire) {
                    return (
                        rel_path,
                        hint_size,
                        Err("任务已被用户取消（源盘文件已安全保留）".to_string()),
                    );
                }

                let rel_for_cb = rel_path.clone();
                let fname_for_cb = file_name.clone();
                let st_for_cb = state_c.clone();
                let jid_for_cb = job_id_c.clone();
                let app_for_cb = app_c.clone();

                let res = stream_copy_single_file_direct(
                    &client_c,
                    &base_c,
                    &tok_c,
                    px_c.as_deref(),
                    &src_dir_c,
                    &dst_dir_c,
                    &file_name,
                    &dst_name_c,
                    hint_size,
                    &cancel_c,
                    move |prog: DirectFileProgress| {
                        let DirectFileProgress {
                            transferred: xfer,
                            speed_bps: bps,
                            stage,
                            note,
                        } = prog;
                        let emit_info = if let Ok(mut g) = st_for_cb.lock() {
                            g.in_flight.insert(
                                rel_for_cb.clone(),
                                (fname_for_cb.clone(), xfer, hint_size, bps, stage, note.clone()),
                            );
                            if g.last_emit.elapsed() >= Duration::from_millis(160)
                                || matches!(stage, "finalizing" | "retrying" | "reconnecting" | "resumed")
                            {
                                g.last_emit = Instant::now();
                                let cur_done_files = base_done_files + g.done_files;
                                let inflight_bytes: u64 =
                                    g.in_flight.values().map(|(_, x, _, _, _, _)| *x).sum();
                                let total_bps: u64 =
                                    g.in_flight.values().map(|(_, _, _, b, _, _)| *b).sum();
                                let cur_bytes = base_done_bytes
                                    .saturating_add(g.done_bytes)
                                    .saturating_add(inflight_bytes);
                                let pct = if total_bytes > 0 {
                                    ((cur_bytes as f64 / total_bytes as f64) * 100.0)
                                        .clamp(1.0, 99.0)
                                } else if total_files > 0 {
                                    ((cur_done_files as f64 / total_files as f64) * 100.0)
                                        .clamp(1.0, 99.0)
                                } else {
                                    50.0
                                };
                                let file_pct = if hint_size > 0 {
                                    ((xfer as f64 / hint_size as f64) * 100.0).clamp(0.0, 100.0)
                                } else {
                                    0.0
                                };
                                let spd_str = format_speed_brief(total_bps);
                                let status_txt = if total_files <= 1 {
                                    // 单文件卡片标题已展示文件名，底部精简为高信息密度状态，杜绝手机窄屏截断速率与重连提示
                                    match stage {
                                        "finalizing" => note
                                            .clone()
                                            .unwrap_or_else(|| "正在校验落盘...".to_string()),
                                        "reconnecting" => {
                                            let base_note = note
                                                .clone()
                                                .unwrap_or_else(|| "网络抖动 · 自动续传中".to_string());
                                            format!("{base_note}（已保留 {file_pct:.0}%）")
                                        }
                                        "retrying" => note
                                            .clone()
                                            .unwrap_or_else(|| "网络波动自动重试中...".to_string()),
                                        "resumed" => {
                                            let tag = note
                                                .clone()
                                                .unwrap_or_else(|| "断点续传".to_string());
                                            format!("{tag} · 已续接 {file_pct:.0}%")
                                        }
                                        _ => {
                                            let prefix = note
                                                .as_deref()
                                                .filter(|s| !s.is_empty())
                                                .map(|s| format!("{s} · "))
                                                .unwrap_or_default();
                                            let bytes_part = if hint_size > 0 {
                                                format!(
                                                    "{} / {}",
                                                    format_bytes_brief(xfer.min(hint_size)),
                                                    format_bytes_brief(hint_size)
                                                )
                                            } else {
                                                format!("{file_pct:.0}%")
                                            };
                                            if spd_str.is_empty() {
                                                format!("{prefix}{bytes_part}")
                                            } else {
                                                format!("{prefix}{bytes_part} · {spd_str}")
                                            }
                                        }
                                    }
                                } else {
                                    let detail = match stage {
                                        "finalizing" => {
                                            format!("{fname_for_cb} (校验落盘中...)")
                                        }
                                        "reconnecting" => {
                                            format!("{fname_for_cb} (分块续传 · 已保留 {file_pct:.0}%)")
                                        }
                                        "retrying" => {
                                            format!("{fname_for_cb} (网络波动自动重试中...)")
                                        }
                                        _ => {
                                            if spd_str.is_empty() {
                                                format!("{fname_for_cb} ({file_pct:.0}%)")
                                            } else {
                                                format!("{fname_for_cb} ({file_pct:.0}% · {spd_str})")
                                            }
                                        }
                                    };
                                    format!(
                                        "已完成 {cur_done_files} / 共 {total_files} 个文件 · {detail}"
                                    )
                                };
                                Some((cur_done_files, pct, total_bps, status_txt))
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if let Some((cur_done, pct, total_bps, status_txt)) = emit_info {
                            let jid = jid_for_cb.clone();
                            let ah = app_for_cb.clone();
                            tokio::spawn(async move {
                                update_job_and_emit(&jid, ah.as_ref(), false, |s| {
                                    if s.state == "running" {
                                        s.files_done = cur_done;
                                        s.files_total = total_files;
                                        s.progress = pct;
                                        s.speed_bps = total_bps;
                                        s.status_text = status_txt;
                                    }
                                })
                                .await;
                            });
                        }
                    },
                )
                .await;

                // 单文件终结，更新完成计数并立即推送 UI
                let settled_info = if let Ok(mut g) = state_c.lock() {
                    g.in_flight.remove(&rel_path);
                    if let Ok(actual_sz) = &res {
                        g.done_files += 1;
                        g.done_bytes = g.done_bytes.saturating_add((*actual_sz).max(hint_size));
                    }
                    let cur_done_files = base_done_files + g.done_files;
                    let inflight_bytes: u64 =
                        g.in_flight.values().map(|(_, x, _, _, _, _)| *x).sum();
                    let rem_bps: u64 =
                        g.in_flight.values().map(|(_, _, _, b, _, _)| *b).sum();
                    let cur_bytes = base_done_bytes
                        .saturating_add(g.done_bytes)
                        .saturating_add(inflight_bytes);
                    let pct = if total_bytes > 0 {
                        ((cur_bytes as f64 / total_bytes as f64) * 100.0).clamp(1.0, 99.0)
                    } else if total_files > 0 {
                        ((cur_done_files as f64 / total_files as f64) * 100.0).clamp(1.0, 99.0)
                    } else {
                        99.0
                    };
                    Some((cur_done_files, pct, rem_bps))
                } else {
                    None
                };

                if let Some((cur_done, pct, rem_bps)) = settled_info {
                    update_job_and_emit(&job_id_c, app_c.as_ref(), true, |s| {
                        if s.state == "running" {
                            s.files_done = cur_done;
                            s.files_total = total_files;
                            s.progress = pct;
                            s.speed_bps = rem_bps;
                            s.status_text = if total_files <= 1 {
                                "传输完成 · 准备校验字节完整性...".to_string()
                            } else {
                                format!("已完成 {cur_done} / 共 {total_files} 个文件")
                            };
                        }
                    })
                    .await;
                }

                (rel_path, hint_size, res)
            }
        })
        .buffer_unordered(eff_conc)
        .collect()
        .await;

    check_cancelled(Some(cancel_flag))?;

    let mut ok_count = 0usize;
    let mut ok_bytes = 0u64;
    let mut failures: Vec<(String, String)> = Vec::new();
    let mut hard_stop = false;

    for (rel_path, hint_size, res) in results {
        match res {
            Ok(actual_sz) => {
                ok_count += 1;
                ok_bytes = ok_bytes.saturating_add(actual_sz.max(hint_size));
            }
            Err(err) => {
                if is_hard_business_rejection(&err) {
                    hard_stop = true;
                }
                failures.push((rel_path, err));
            }
        }
    }

    Ok((ok_count, ok_bytes, failures, hard_stop))
}

/// 执行文件夹跨盘复制/安全移动协程（显式目录树同步 + 逐批子文件提交 + 删源前强制对账锁）
#[allow(clippy::too_many_arguments)]
async fn run_folder_cloud_copy_job(
    job_id: String,
    transfer_engine: Arc<TransferEngine>,
    item: CloudStagingEntryInput,
    dst_dir: String,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
    retry_target_root: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    app: Option<AppHandle>,
) {
    let run_result: Result<(), String> = async {
        let clean_src_dir = validate_mounted_cloud_dir(&item.src_dir)?;
        let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;
        let src_root = join_cloud_path(&clean_src_dir, &item.name);

        if clean_src_dir == clean_dst_dir {
            return Err(format!("源目录与目标目录相同 ({clean_src_dir})"));
        }
        if clean_dst_dir == src_root || clean_dst_dir.starts_with(&format!("{src_root}/")) {
            return Err(format!(
                "不能将文件夹「{}」保存到其自身或子目录内",
                item.name
            ));
        }

        let mgr_arc = transfer_engine.ol_manager_arc();
        wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&src_root, &clean_dst_dir]).await;

        let (_short_client, base_url, token, effective_proxy) = {
            let mut mgr = mgr_arc.lock().await;
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, mgr.resolved_proxy.effective_proxy.clone())
        };
        let control_client = build_openlist_control_client()?;

        // 1. 后台异步扫描源文件夹完整目录树（强制 refresh: true + 300ms 节流 + 取消控制）
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "scanning".to_string();
            s.progress = 0.0;
            s.status_text = "正在刷新扫描源文件夹目录结构...".to_string();
            s.error = None;
            s.circuit_broken = false;
            s.mismatch_details.clear();
        })
        .await;

        let job_id_scan = job_id.clone();
        let app_scan = app.clone();
        let last_scan_emit = std::sync::Mutex::new(Instant::now() - Duration::from_secs(1));

        let src_tree = scan_cloud_tree_strict(
            &control_client,
            &base_url,
            &token,
            &src_root,
            Some(&cancel_flag),
            |files_found, dirs_found| {
                if let Ok(mut last) = last_scan_emit.lock() {
                    if last.elapsed() >= Duration::from_millis(220) {
                        *last = Instant::now();
                        let jid = job_id_scan.clone();
                        let ah = app_scan.clone();
                        tokio::spawn(async move {
                            update_job_and_emit(&jid, ah.as_ref(), false, |s| {
                                if s.state == "scanning" {
                                    s.files_total = files_found;
                                    s.status_text = format!(
                                        "正在扫描源目录结构（已发现 {files_found} 个文件 · {dirs_found} 个子目录）..."
                                    );
                                }
                            })
                            .await;
                        });
                    }
                }
            },
        )
        .await?;

        let total_files = src_tree.files.len();
        let total_bytes = src_tree.total_bytes();

        // 2. 确定目标根文件夹路径（重试时复用原目标根路径，只补传未完成项！）
        let (final_folder_name, target_root_path, rename_to, inspect_existing_dst) =
            if let Some(existing_root) = retry_target_root.filter(|s| !s.trim().is_empty()) {
                let clean_existing = validate_mounted_cloud_dir(&existing_root)?;
                let leaf = clean_existing
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&item.name)
                    .to_string();
                let ren = if leaf != item.name {
                    Some(leaf.clone())
                } else {
                    None
                };
                (leaf, clean_existing, ren, true)
            } else {
                let dst_parent_listing = list_directory_refresh_strict(
                    &control_client,
                    &base_url,
                    &token,
                    &clean_dst_dir,
                    Some(&cancel_flag),
                )
                .await?;
                let mut existing_lower: HashSet<String> = dst_parent_listing
                    .items
                    .iter()
                    .map(|e| e.name.trim().to_ascii_lowercase())
                    .collect();
                let item_lower = item.name.trim().to_ascii_lowercase();
                let has_conflict = existing_lower.contains(&item_lower);

                if has_conflict {
                    match conflict_policy {
                        ConflictPolicy::Skip => {
                            update_job_and_emit(&job_id, app.as_ref(), true, |s| {
                                s.state = "skipped".to_string();
                                s.progress = 100.0;
                                s.files_total = total_files;
                                s.status_text = "目标同名文件夹已存在 · 已跳过（源安全）".to_string();
                                s.error = None;
                            })
                            .await;
                            return Ok(());
                        }
                        ConflictPolicy::Rename => {
                            let (new_name, renamed) = compute_non_conflicting_name(
                                &item.name,
                                &mut existing_lower,
                                true,
                            )?;
                            let target_root = join_cloud_path(&clean_dst_dir, &new_name);
                            (
                                new_name.clone(),
                                target_root,
                                if renamed { Some(new_name) } else { None },
                                false,
                            )
                        }
                        ConflictPolicy::Overwrite => {
                            let target_root = join_cloud_path(&clean_dst_dir, &item.name);
                            (item.name.clone(), target_root, None, true)
                        }
                    }
                } else {
                    let target_root = join_cloud_path(&clean_dst_dir, &item.name);
                    (item.name.clone(), target_root, None, false)
                }
            };

        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "running".to_string();
            s.target_root_path = target_root_path.clone();
            s.rename_to = rename_to.clone();
            s.files_total = total_files;
            s.size = total_bytes;
            s.status_text = format!(
                "正在目标盘创建目录结构（共 {} 个子目录 · {} 个文件）...",
                src_tree.dirs.len(),
                total_files
            );
        })
        .await;

        // 3. 在目标盘逐层创建目录结构（根目录 + 按深度升序的子目录，严格 300ms 节流）
        ensure_cloud_dir_exists(
            &control_client,
            &base_url,
            &token,
            &target_root_path,
            Some(&cancel_flag),
        )
        .await
        .map_err(|e| format!("创建目标根文件夹「{target_root_path}」失败: {e}"))?;

        let mut sorted_dirs: Vec<String> = src_tree.dirs.iter().cloned().collect();
        sorted_dirs.sort_by_key(|d| (d.matches('/').count(), d.len()));

        for rel_dir in &sorted_dirs {
            sleep_interruptible(DIR_OP_THROTTLE_MS, Some(&cancel_flag)).await?;
            let dst_sub_dir = join_cloud_path(&target_root_path, rel_dir);
            ensure_cloud_dir_exists(
                &control_client,
                &base_url,
                &token,
                &dst_sub_dir,
                Some(&cancel_flag),
            )
            .await
            .map_err(|e| format!("创建目标子目录「{rel_dir}」失败: {e}"))?;
        }

        // 4. 若是重试或目标目录已存在，刷新检查已落盘文件：已存在且字节数一致的自动跳过，残缺文件清理重传！
        let existing_dst_files: BTreeMap<String, u64> = if inspect_existing_dst {
            scan_cloud_tree_strict(
                &control_client,
                &base_url,
                &token,
                &target_root_path,
                Some(&cancel_flag),
                |_, _| {},
            )
            .await
            .map(|t| t.files)
            .unwrap_or_default()
        } else {
            BTreeMap::new()
        };

        // 按相对子目录分组待传子文件
        let mut grouped_files: BTreeMap<String, Vec<(String, String, u64)>> = BTreeMap::new();
        let mut already_done_files = 0usize;
        let mut already_done_bytes = 0u64;

        for (rel_path, &src_size) in &src_tree.files {
            if let Some(&dst_size) = existing_dst_files.get(rel_path) {
                if dst_size == src_size && (src_size == 0 || dst_size > 0) {
                    already_done_files += 1;
                    already_done_bytes = already_done_bytes.saturating_add(src_size);
                    continue;
                }
                // 目标存在同名但字节数不匹配的残缺文件，先从目标删掉避免复制冲突
                let (rel_dir, fname) = match rel_path.rsplit_once('/') {
                    Some((d, f)) => (d, f),
                    None => ("", rel_path.as_str()),
                };
                let dst_parent = if rel_dir.is_empty() {
                    target_root_path.clone()
                } else {
                    join_cloud_path(&target_root_path, rel_dir)
                };
                let _ = remove_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &dst_parent,
                    vec![fname.to_string()],
                )
                .await;
            }

            let (rel_dir, fname) = match rel_path.rsplit_once('/') {
                Some((d, f)) => (d.to_string(), f.to_string()),
                None => (String::new(), rel_path.clone()),
            };
            grouped_files
                .entry(rel_dir)
                .or_default()
                .push((rel_path.clone(), fname, src_size));
        }

        let mut cumulative_done_files = already_done_files;
        let mut cumulative_done_bytes = already_done_bytes;
        let mut copy_failures: Vec<(String, String)> = Vec::new();
        let mut consecutive_hard_stops = 0u32;

        // 读取用户并发配置：解除旧版硬编码 2/4 封顶，充分释放多路高并发吞吐
        let user_conc = transfer_engine.snapshot().await.concurrency_limit;
        let use_direct_stream_default = needs_rust_direct_stream_copy(&src_root, &target_root_path);
        let is_computer_src =
            CloudDriveKind::from_driver_or_path("", &src_root) == CloudDriveKind::Computer;
        let domestic_limited = involves_rate_limited_domestic_drive(&src_root, &target_root_path);
        let batch_size = if is_computer_src {
            user_conc.clamp(1, 4)
        } else if domestic_limited {
            user_conc.clamp(2, 6)
        } else {
            user_conc.clamp(4, 12)
        };

        if total_files > 0 {
            update_job_and_emit(&job_id, app.as_ref(), true, |s| {
                s.files_done = cumulative_done_files;
                s.files_total = total_files;
                s.progress = if total_bytes > 0 {
                    (cumulative_done_bytes as f64 / total_bytes as f64 * 100.0).clamp(0.0, 99.0)
                } else {
                    (cumulative_done_files as f64 / total_files as f64 * 100.0).clamp(0.0, 99.0)
                };
                s.status_text = if already_done_files > 0 {
                    format!(
                        "断点续传 · 已跳过 {already_done_files} 个已校验文件，正在补传剩余 {} 个文件",
                        total_files.saturating_sub(already_done_files)
                    )
                } else if use_direct_stream_default && is_computer_src {
                    format!("已完成 0 / 共 {total_files} 个文件 · 已启用电脑分块直传（断点续传）")
                } else if use_direct_stream_default {
                    format!("已完成 0 / 共 {total_files} 个文件 · 已启用干净流式直传通道")
                } else {
                    format!("已完成 0 / 共 {total_files} 个文件 · 正在提交 OpenList 跨盘队列")
                };
            })
            .await;
        }

        // 5. 按目录分批传输每个子文件：
        // - 电脑源 / 阿里云盘等 -> 夸克网盘直走 Rust 干净流式/分块直传（彻底免疫 OpenList 双流互掐、sha1 非法与限流超时）；
        // - 其他跨盘走 OpenList POST /api/fs/copy，并在遇到 sha1 / callback admission / 超时错误时自动无缝切入流式直传补传！
        'outer: for (rel_dir, files_in_dir) in grouped_files {
            check_cancelled(Some(&cancel_flag))?;
            let src_sub_dir = if rel_dir.is_empty() {
                src_root.clone()
            } else {
                join_cloud_path(&src_root, &rel_dir)
            };
            let dst_sub_dir = if rel_dir.is_empty() {
                target_root_path.clone()
            } else {
                join_cloud_path(&target_root_path, &rel_dir)
            };

            if use_direct_stream_default || needs_rust_direct_stream_copy(&src_sub_dir, &dst_sub_dir) {
                let (ok_cnt, ok_bytes, fails, hard_stop) = run_direct_stream_file_list(
                    &job_id,
                    &control_client,
                    &base_url,
                    &token,
                    effective_proxy.as_deref(),
                    &src_sub_dir,
                    &dst_sub_dir,
                    &files_in_dir,
                    None,
                    batch_size,
                    cumulative_done_files,
                    total_files,
                    cumulative_done_bytes,
                    total_bytes,
                    &cancel_flag,
                    app.as_ref(),
                )
                .await?;

                cumulative_done_files += ok_cnt;
                cumulative_done_bytes = cumulative_done_bytes.saturating_add(ok_bytes);
                if !fails.is_empty() {
                    copy_failures.extend(fails);
                }
                if hard_stop {
                    break 'outer;
                }
                continue;
            }

            for chunk in files_in_dir.chunks(batch_size) {
                check_cancelled(Some(&cancel_flag))?;
                let _ol_slot = acquire_cross_cloud_slot(&cancel_flag).await?;
                let (ok_cnt, ok_bytes, fails, hard_stop) = submit_and_wait_file_batch(
                    &job_id,
                    &control_client,
                    &base_url,
                    &token,
                    &src_sub_dir,
                    &dst_sub_dir,
                    chunk,
                    cumulative_done_files,
                    total_files,
                    cumulative_done_bytes,
                    total_bytes,
                    &cancel_flag,
                    app.as_ref(),
                )
                .await?;
                drop(_ol_slot);

                cumulative_done_files += ok_cnt;
                cumulative_done_bytes = cumulative_done_bytes.saturating_add(ok_bytes);

                // 对因 sha1 非法 / callback admission / 瞬时断流失败的子文件自动无缝回退到 Rust 流式通道补传
                let mut retry_via_stream: Vec<(String, String, u64)> = Vec::new();
                for (rel, reason) in fails {
                    if should_fallback_to_rust_stream(&reason) {
                        if let Some(found) = chunk.iter().find(|(r, _, _)| r == &rel) {
                            retry_via_stream.push(found.clone());
                            continue;
                        }
                    }
                    copy_failures.push((rel, reason));
                }

                if !retry_via_stream.is_empty() && !hard_stop {
                    let (fb_ok, fb_bytes, fb_fails, fb_hard) = run_direct_stream_file_list(
                        &job_id,
                        &control_client,
                        &base_url,
                        &token,
                        effective_proxy.as_deref(),
                        &src_sub_dir,
                        &dst_sub_dir,
                        &retry_via_stream,
                        None,
                        batch_size.min(2),
                        cumulative_done_files,
                        total_files,
                        cumulative_done_bytes,
                        total_bytes,
                        &cancel_flag,
                        app.as_ref(),
                    )
                    .await?;
                    cumulative_done_files += fb_ok;
                    cumulative_done_bytes = cumulative_done_bytes.saturating_add(fb_bytes);
                    if !fb_fails.is_empty() {
                        copy_failures.extend(fb_fails);
                    }
                    if fb_hard {
                        break 'outer;
                    }
                }

                if hard_stop {
                    consecutive_hard_stops += 1;
                    if consecutive_hard_stops >= 2 {
                        break 'outer;
                    }
                } else {
                    consecutive_hard_stops = 0;
                }
            }
        }

        // 6. 保命底线：无论后台返回什么，删源前必须执行不可绕过的 `verify_before_remove` 双端刷新对账！
        check_cancelled(Some(&cancel_flag))?;
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "verifying".to_string();
            s.progress = 99.0;
            s.speed_bps = 0;
            s.files_done = cumulative_done_files;
            s.files_total = total_files;
            s.status_text = format!(
                "正在强制刷新双端目录执行 1:1 字节对账（共 {total_files} 个文件）..."
            );
        })
        .await;

        let report = verify_before_remove(
            &control_client,
            &base_url,
            &token,
            &clean_src_dir,
            &item.name,
            &clean_dst_dir,
            &final_folder_name,
            true,
            Some(&cancel_flag),
        )
        .await?;

        // 对账未 100% 通过或存在复制失败项：绝对禁止删除源文件夹！
        if !report.matched || report.empty_dst_circuit_break || report.failed_files > 0 {
            let mut merged_details = report.mismatch_details.clone();
            for (rel, reason) in copy_failures {
                push_detail_capped(&mut merged_details, format!("传输报错 {rel}: {reason}"));
            }

            update_job_and_emit(&job_id, app.as_ref(), true, |s| {
                s.state = "failed".to_string();
                s.speed_bps = 0;
                s.progress = if total_files > 0 {
                    (report.verified_files as f64 / total_files as f64 * 100.0).clamp(0.0, 99.0)
                } else {
                    0.0
                };
                s.files_done = report.verified_files;
                s.files_total = report.src_total_files;
                s.files_failed = report.failed_files;
                s.verified_files = report.verified_files;
                s.source_deleted = false;
                s.circuit_broken = report.empty_dst_circuit_break;
                s.mismatch_details = merged_details;
                s.status_text = if report.empty_dst_circuit_break {
                    "红色熔断拦截 · 目标为空 · 源盘已保护".to_string()
                } else {
                    format!(
                        "对账未通过（{}/{}）· 源文件夹已安全保留",
                        report.verified_files, report.src_total_files
                    )
                };
                s.error = Some(report.summary_message.clone());
            })
            .await;
            return Ok(());
        }

        // 7. 对账 100% 一致后，Move 模式才执行源盘删源！
        let mut source_deleted = false;
        if operation == TransferOperation::Move {
            // 删源前最后一次取消闸门：一旦取消，绝对禁止调用 /api/fs/remove！
            check_cancelled(Some(&cancel_flag))?;
            remove_entries(
                &control_client,
                &base_url,
                &token,
                &clean_src_dir,
                vec![item.name.clone()],
            )
            .await
            .map_err(|e| {
                format!(
                    "目标文件夹 {} 个文件已 100% 校验通过，但删除源盘文件夹失败: {e}",
                    report.verified_files
                )
            })?;
            source_deleted = true;
        }

        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "completed".to_string();
            s.progress = 100.0;
            s.speed_bps = 0;
            s.files_done = report.verified_files;
            s.files_total = report.src_total_files;
            s.files_failed = 0;
            s.verified_files = report.verified_files;
            s.source_deleted = source_deleted;
            s.circuit_broken = false;
            s.mismatch_details.clear();
            s.error = None;
            s.status_text = if operation == TransferOperation::Move && source_deleted {
                if report.src_total_files > 0 {
                    format!(
                        "已安全移动 · {}/{} 个文件 1:1 校验通过",
                        report.verified_files, report.src_total_files
                    )
                } else {
                    "已安全移动空文件夹".to_string()
                }
            } else if report.src_total_files > 0 {
                format!(
                    "已复制完成 · {}/{} 个文件 1:1 校验通过",
                    report.verified_files, report.src_total_files
                )
            } else {
                "已复制空文件夹".to_string()
            };
        })
        .await;

        Ok(())
    }
    .await;

    if let Err(err) = run_result {
        let cancelled = cancel_flag.load(Ordering::Acquire);
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = if cancelled {
                "cancelled".to_string()
            } else {
                "failed".to_string()
            };
            s.speed_bps = 0;
            s.source_deleted = false;
            s.status_text = if cancelled {
                "已取消 · 源文件夹安全保留".to_string()
            } else {
                "跨盘传输中止 · 源文件夹安全保留".to_string()
            };
            s.error = Some(err);
        })
        .await;
    }
}

/// 执行单文件跨盘复制/安全移动协程（提交 POST /api/fs/copy + 轮询 done + 强制 verify_before_remove 对账）
#[allow(clippy::too_many_arguments)]
async fn run_single_file_cloud_copy_job(
    job_id: String,
    transfer_engine: Arc<TransferEngine>,
    item: CloudStagingEntryInput,
    dst_dir: String,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
    cancel_flag: Arc<AtomicBool>,
    app: Option<AppHandle>,
) {
    let run_result: Result<(), String> = async {
        let clean_src_dir = validate_mounted_cloud_dir(&item.src_dir)?;
        let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;
        let src_full = join_cloud_path(&clean_src_dir, &item.name);

        if clean_src_dir == clean_dst_dir {
            return Err(format!("源目录与目标目录相同 ({clean_src_dir})"));
        }

        let mgr_arc = transfer_engine.ol_manager_arc();
        wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&src_full, &clean_dst_dir]).await;

        let (_short_client, base_url, token, effective_proxy) = {
            let mut mgr = mgr_arc.lock().await;
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, mgr.resolved_proxy.effective_proxy.clone())
        };
        let control_client = build_openlist_control_client()?;

        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "queued".to_string();
            s.files_total = 1;
            s.status_text = "正在核验源文件元数据并准备提交...".to_string();
            s.error = None;
            s.circuit_broken = false;
            s.mismatch_details.clear();
        })
        .await;

        // 1. 强制刷新源父目录获取权威文件大小，杜绝以 0 字节错误基准对账
        let src_listing = list_directory_refresh_strict(
            &control_client,
            &base_url,
            &token,
            &clean_src_dir,
            Some(&cancel_flag),
        )
        .await?;
        let Some(src_meta) = src_listing
            .items
            .iter()
            .find(|e| e.name == item.name && !e.is_dir)
        else {
            return Err(format!("源文件「{src_full}」不存在或已变更"));
        };
        let authoritative_size = src_meta.size;

        // 2. 冲突检测（强制刷新目标父目录）
        let dst_listing = list_directory_refresh_strict(
            &control_client,
            &base_url,
            &token,
            &clean_dst_dir,
            Some(&cancel_flag),
        )
        .await?;
        let mut existing_lower: HashSet<String> = dst_listing
            .items
            .iter()
            .map(|e| e.name.trim().to_ascii_lowercase())
            .collect();
        let has_conflict = existing_lower.contains(&item.name.trim().to_ascii_lowercase());

        let use_direct = needs_rust_direct_stream_copy(&clean_src_dir, &clean_dst_dir);
        let is_computer_src =
            CloudDriveKind::from_driver_or_path("", &clean_src_dir) == CloudDriveKind::Computer;
        let mut final_name = item.name.clone();
        let mut copy_dst_dir = clean_dst_dir.clone();
        let mut temp_sub_dir: Option<String> = None;

        if has_conflict {
            match conflict_policy {
                ConflictPolicy::Skip => {
                    update_job_and_emit(&job_id, app.as_ref(), true, |s| {
                        s.state = "skipped".to_string();
                        s.progress = 100.0;
                        s.speed_bps = 0;
                        s.status_text = "目标同名文件已存在 · 已跳过（源安全）".to_string();
                    })
                    .await;
                    return Ok(());
                }
                ConflictPolicy::Overwrite => {
                    let _ = remove_entries(
                        &control_client,
                        &base_url,
                        &token,
                        &clean_dst_dir,
                        vec![item.name.clone()],
                    )
                    .await;
                }
                ConflictPolicy::Rename => {
                    let (new_name, renamed) =
                        compute_non_conflicting_name(&item.name, &mut existing_lower, false)?;
                    if renamed {
                        final_name = new_name;
                        if !use_direct {
                            let rand_tag: u32 = rand::random();
                            let tmp_name = format!(".cg_rn_{rand_tag:08x}");
                            let tmp_dir = join_cloud_path(&clean_dst_dir, &tmp_name);
                            make_directory(&control_client, &base_url, &token, &tmp_dir).await?;
                            copy_dst_dir = tmp_dir.clone();
                            temp_sub_dir = Some(tmp_dir);
                        }
                    }
                }
            }
        }

        let target_root_path = join_cloud_path(&clean_dst_dir, &final_name);
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "running".to_string();
            s.size = authoritative_size;
            s.speed_bps = 0;
            s.target_root_path = target_root_path.clone();
            s.rename_to = if final_name != item.name {
                Some(final_name.clone())
            } else {
                None
            };
            s.status_text = if use_direct && is_computer_src {
                "正在建立电脑分块直连通道（断点续传）...".to_string()
            } else if use_direct {
                "正在启动高速直连流通道...".to_string()
            } else {
                "正在提交 OpenList 跨盘复制任务...".to_string()
            };
        })
        .await;

        // 3. 单文件跨盘传输：电脑源 / 阿里云盘等 -> 夸克直走分块/干净流式通道，其他路径走 OpenList 队列并在遇错误时无缝回退
        let batch = vec![(item.name.clone(), item.name.clone(), authoritative_size)];
        let (ok_cnt, failures) = if use_direct || needs_rust_direct_stream_copy(&clean_src_dir, &copy_dst_dir) {
            let direct_dst_name = if temp_sub_dir.is_none() {
                Some(final_name.as_str())
            } else {
                None
            };
            let (ok, _, fails, _) = run_direct_stream_file_list(
                &job_id,
                &control_client,
                &base_url,
                &token,
                effective_proxy.as_deref(),
                &clean_src_dir,
                &copy_dst_dir,
                &batch,
                direct_dst_name,
                1,
                0,
                1,
                0,
                authoritative_size,
                &cancel_flag,
                app.as_ref(),
            )
            .await?;
            (ok, fails)
        } else {
            let _ol_slot = acquire_cross_cloud_slot(&cancel_flag).await?;
            let (ok, _, fails, _) = submit_and_wait_file_batch(
                &job_id,
                &control_client,
                &base_url,
                &token,
                &clean_src_dir,
                &copy_dst_dir,
                &batch,
                0,
                1,
                0,
                authoritative_size,
                &cancel_flag,
                app.as_ref(),
            )
            .await?;
            drop(_ol_slot);

            if ok == 0
                && fails
                    .first()
                    .map(|(_, e)| should_fallback_to_rust_stream(e))
                    .unwrap_or(false)
            {
                let (fb_ok, _, fb_fails, _) = run_direct_stream_file_list(
                    &job_id,
                    &control_client,
                    &base_url,
                    &token,
                    effective_proxy.as_deref(),
                    &clean_src_dir,
                    &copy_dst_dir,
                    &batch,
                    None,
                    1,
                    0,
                    1,
                    0,
                    authoritative_size,
                    &cancel_flag,
                    app.as_ref(),
                )
                .await?;
                (fb_ok, fb_fails)
            } else {
                (ok, fails)
            }
        };

        if ok_cnt == 0 {
            if let Some(tmp_dir) = &temp_sub_dir {
                if let Some(leaf) = tmp_dir.rsplit('/').next().filter(|s| !s.is_empty()) {
                    let _ = remove_entries(
                        &control_client,
                        &base_url,
                        &token,
                        &clean_dst_dir,
                        vec![leaf.to_string()],
                    )
                    .await;
                }
            }
            let reason = failures
                .into_iter()
                .next()
                .map(|(_, e)| e)
                .unwrap_or_else(|| "OpenList 跨盘复制失败（源盘文件已安全保留）".to_string());
            return Err(reason);
        }

        // 若使用了自动重命名临时目录：先同盘改名 -> 同盘 move 归位 -> 清理临时空目录
        if let Some(tmp_dir) = temp_sub_dir {
            let copied_in_tmp = join_cloud_path(&tmp_dir, &item.name);
            if final_name != item.name {
                rename_entry(
                    &control_client,
                    &base_url,
                    &token,
                    &copied_in_tmp,
                    &final_name,
                )
                .await
                .map_err(|e| format!("复制已完成，但自动重命名失败（源盘安全保留）: {e}"))?;
            }
            let mv_resp = control_client
                .post(format!("{base_url}/api/fs/move"))
                .header("Authorization", &token)
                .json(&json!({
                    "src_dir": tmp_dir,
                    "dst_dir": clean_dst_dir,
                    "names": [final_name],
                }))
                .send()
                .await
                .map_err(|e| format!("同盘归位请求失败（源盘安全保留）: {e}"))?;
            let mv_body: Value = mv_resp
                .json()
                .await
                .map_err(|e| format!("解析同盘归位响应失败（源盘安全保留）: {e}"))?;
            if mv_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500) != 200 {
                let msg = mv_body
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("同盘归位失败");
                return Err(format!("同盘归位失败（源盘安全保留）: {msg}"));
            }
            if let Some(leaf) = tmp_dir.rsplit('/').next().filter(|s| !s.is_empty()) {
                let _ = remove_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &clean_dst_dir,
                    vec![leaf.to_string()],
                )
                .await;
            }
        }

        // 4. 不可绕过的保命底线：删源前强制 refresh: true 字节级 1:1 对账！
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "verifying".to_string();
            s.progress = 99.0;
            s.speed_bps = 0;
            s.status_text = "正在强制刷新目标目录校验文件字节数...".to_string();
        })
        .await;

        let (report, source_deleted) = safe_remove_source_after_verify(
            &control_client,
            &base_url,
            &token,
            &clean_src_dir,
            &item.name,
            &clean_dst_dir,
            &final_name,
            false,
            operation,
            Some(&cancel_flag),
        )
        .await?;

        if !report.matched || report.empty_dst_circuit_break || report.failed_files > 0 {
            update_job_and_emit(&job_id, app.as_ref(), true, |s| {
                s.state = "failed".to_string();
                s.progress = 0.0;
                s.speed_bps = 0;
                s.files_done = 0;
                s.files_total = 1;
                s.files_failed = 1;
                s.verified_files = 0;
                s.source_deleted = false;
                s.circuit_broken = report.empty_dst_circuit_break;
                s.mismatch_details = report.mismatch_details;
                s.status_text = "对账拦截 · 源文件已安全保留".to_string();
                s.error = Some(report.summary_message);
            })
            .await;
            return Ok(());
        }

        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = "completed".to_string();
            s.progress = 100.0;
            s.speed_bps = 0;
            s.files_done = 1;
            s.files_total = 1;
            s.files_failed = 0;
            s.verified_files = 1;
            s.source_deleted = source_deleted;
            s.circuit_broken = false;
            s.mismatch_details.clear();
            s.error = None;
            s.status_text = if operation == TransferOperation::Move && source_deleted {
                "已安全移动 · 字节校验一致".to_string()
            } else {
                "已复制完成 · 字节校验一致".to_string()
            };
        })
        .await;

        Ok(())
    }
    .await;

    if let Err(err) = run_result {
        let cancelled = cancel_flag.load(Ordering::Acquire);
        update_job_and_emit(&job_id, app.as_ref(), true, |s| {
            s.state = if cancelled {
                "cancelled".to_string()
            } else {
                "failed".to_string()
            };
            s.speed_bps = 0;
            s.source_deleted = false;
            s.status_text = if cancelled {
                "已取消 · 源文件安全保留".to_string()
            } else {
                "跨盘传输失败 · 源文件安全保留".to_string()
            };
            s.error = Some(err);
        })
        .await;
    }
}

struct FastMoveCandidate {
    job_id: String,
    item: CloudStagingEntryInput,
    cancel_flag: Arc<AtomicBool>,
}

struct CompletedFastMove {
    job_id: String,
    is_dir: bool,
    rename_to: Option<String>,
    target_root_path: String,
    status_text: String,
}

/// 同盘原生秒移快车道（`mode === 'move' && isSameDrive`）：
/// - 严禁进入递归列举子文件或 `POST /api/fs/copy` 流程；
/// - 严禁对源盘调用任何 `POST /api/fs/remove`；
/// - 仅查询 1 次目标目录顶层列表做同名冲突检查；
/// - 无冲突项按源目录聚合，单次调用 OpenList `POST /api/fs/move` 原子秒移整个文件或文件夹。
async fn run_same_drive_fast_move_batch(
    batch: Vec<FastMoveCandidate>,
    transfer_engine: Arc<TransferEngine>,
    clean_dst_dir: String,
    conflict_policy: ConflictPolicy,
    app: Option<AppHandle>,
) {
    if batch.is_empty() {
        return;
    }

    // 1. 非法路径前置拦截（同目录跳过 / 文件夹移入自身子目录拦截）
    let mut valid_entries: Vec<FastMoveCandidate> = Vec::with_capacity(batch.len());
    for entry in batch {
        if entry.cancel_flag.load(Ordering::Acquire) {
            update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                s.state = "cancelled".to_string();
                s.source_deleted = false;
                s.status_text = "已取消 · 源文件安全保留".to_string();
                s.error = Some("任务已被用户取消（源盘文件已安全保留）".to_string());
            })
            .await;
            continue;
        }

        match validate_same_drive_move_paths(
            &entry.item.src_dir,
            &entry.item.name,
            entry.item.is_dir,
            &clean_dst_dir,
        ) {
            SameDrivePathCheck::SameDir => {
                update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                    s.state = "skipped".to_string();
                    s.progress = 100.0;
                    s.source_deleted = false;
                    s.status_text = "文件已在该目录中 · 已跳过".to_string();
                    s.error = None;
                })
                .await;
            }
            SameDrivePathCheck::IntoSelfSubdir => {
                update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                    s.state = "failed".to_string();
                    s.progress = 0.0;
                    s.source_deleted = false;
                    s.status_text = "路径非法 · 已拦截".to_string();
                    s.error = Some("不能将文件夹移动到自身子目录中".to_string());
                })
                .await;
            }
            SameDrivePathCheck::Ok => {
                valid_entries.push(entry);
            }
        }
    }

    if valid_entries.is_empty() {
        return;
    }

    let mark_all_failed = |entries: &[FastMoveCandidate], err_msg: String, app_ref: Option<AppHandle>| {
        let job_ids: Vec<(String, Arc<AtomicBool>)> = entries
            .iter()
            .map(|e| (e.job_id.clone(), e.cancel_flag.clone()))
            .collect();
        async move {
            for (jid, flag) in job_ids {
                let cancelled = flag.load(Ordering::Acquire);
                let msg = err_msg.clone();
                update_job_and_emit(&jid, app_ref.as_ref(), true, |s| {
                    s.state = if cancelled {
                        "cancelled".to_string()
                    } else {
                        "failed".to_string()
                    };
                    s.source_deleted = false;
                    s.status_text = if cancelled {
                        "已取消 · 源文件安全保留".to_string()
                    } else {
                        "同盘移动失败 · 源文件安全保留".to_string()
                    };
                    s.error = Some(msg);
                })
                .await;
            }
        }
    };

    // 2. 获取 OpenList 凭证并仅查 1 次目标目录顶层列表（严禁递归）
    let mgr_arc = transfer_engine.ol_manager_arc();
    {
        let mut involved: Vec<&str> = Vec::with_capacity(valid_entries.len() + 1);
        involved.push(clean_dst_dir.as_str());
        for entry in &valid_entries {
            involved.push(entry.item.full_path.as_str());
        }
        wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &involved).await;
    }

    let (_short_client, base_url, token) = match {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await
    } {
        Ok(creds) => creds,
        Err(e) => {
            mark_all_failed(&valid_entries, format_diagnostic_error(&e), app).await;
            return;
        }
    };

    let control_client = match build_openlist_control_client() {
        Ok(c) => c,
        Err(e) => {
            mark_all_failed(&valid_entries, e, app).await;
            return;
        }
    };

    // 仅查询 1 次目标目录顶层条目（严禁递归遍历任何子目录）
    let dst_listing = match list_directory_refresh_strict(
        &control_client,
        &base_url,
        &token,
        &clean_dst_dir,
        None,
    )
    .await
    {
        Ok(listing) => listing,
        Err(e) => {
            mark_all_failed(
                &valid_entries,
                format!("读取目标目录顶层列表失败（源文件完好保留）: {}", format_diagnostic_error(&e)),
                app,
            )
            .await;
            return;
        }
    };

    // 目标目录顶层同名索引：lowercase -> (精确名称, is_dir)
    let mut dst_entries_by_lower: HashMap<String, (String, bool)> = HashMap::new();
    let mut existing_lower: HashSet<String> = HashSet::new();
    for item in &dst_listing.items {
        let lower = item.name.trim().to_ascii_lowercase();
        existing_lower.insert(lower.clone());
        dst_entries_by_lower.insert(lower, (item.name.clone(), item.is_dir));
    }

    // 3. 将无同名冲突项按 src_dir 聚合，冲突项按策略单独处理
    let mut direct_groups: BTreeMap<String, Vec<FastMoveCandidate>> = BTreeMap::new();
    let mut conflict_items: Vec<(FastMoveCandidate, String, bool)> = Vec::new();

    for entry in valid_entries {
        if entry.cancel_flag.load(Ordering::Acquire) {
            update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                s.state = "cancelled".to_string();
                s.source_deleted = false;
                s.status_text = "已取消 · 源文件安全保留".to_string();
                s.error = Some("任务已被用户取消（源盘文件已安全保留）".to_string());
            })
            .await;
            continue;
        }

        let item_lower = entry.item.name.trim().to_ascii_lowercase();
        if let Some((existing_exact_name, existing_is_dir)) =
            dst_entries_by_lower.get(&item_lower).cloned()
        {
            conflict_items.push((entry, existing_exact_name, existing_is_dir));
        } else {
            // 预先占位，防止同批不同源目录的同名项撞车
            existing_lower.insert(item_lower.clone());
            dst_entries_by_lower.insert(item_lower, (entry.item.name.clone(), entry.item.is_dir));
            direct_groups
                .entry(entry.item.src_dir.clone())
                .or_default()
                .push(entry);
        }
    }

    let mut completed_updates: Vec<CompletedFastMove> = Vec::new();
    let mut succeeded_src_dirs: HashSet<String> = HashSet::new();

    // 3A. 无同名冲突（最常见情况）：同一 src_dir 聚合为单次 POST /api/fs/move
    for (src_dir, group) in direct_groups {
        let mut active_group: Vec<FastMoveCandidate> = Vec::with_capacity(group.len());
        for entry in group {
            if entry.cancel_flag.load(Ordering::Acquire) {
                update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                    s.state = "cancelled".to_string();
                    s.source_deleted = false;
                    s.status_text = "已取消 · 源文件安全保留".to_string();
                    s.error = Some("任务已被用户取消（源盘文件已安全保留）".to_string());
                })
                .await;
            } else {
                active_group.push(entry);
            }
        }
        if active_group.is_empty() {
            continue;
        }

        let batch_names: Vec<String> = active_group.iter().map(|e| e.item.name.clone()).collect();
        let started_at = Instant::now();
        match move_entries(
            &control_client,
            &base_url,
            &token,
            &src_dir,
            &clean_dst_dir,
            batch_names,
        )
        .await
        {
            Ok(()) => {
                let elapsed_str = format_fast_move_elapsed(started_at.elapsed());
                succeeded_src_dirs.insert(src_dir.clone());
                for entry in active_group {
                    completed_updates.push(CompletedFastMove {
                        job_id: entry.job_id,
                        is_dir: entry.item.is_dir,
                        rename_to: None,
                        target_root_path: join_cloud_path(&clean_dst_dir, &entry.item.name),
                        status_text: format!("同盘秒移完成 · 耗时 {elapsed_str}"),
                    });
                }
            }
            Err(batch_err) => {
                if active_group.len() == 1 {
                    let entry = active_group.into_iter().next().unwrap();
                    let diag = format_diagnostic_error(&batch_err);
                    update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                        s.state = "failed".to_string();
                        s.progress = 0.0;
                        s.source_deleted = false;
                        s.status_text = "同盘移动失败 · 源文件安全保留".to_string();
                        s.error = Some(diag);
                    })
                    .await;
                } else {
                    // 批量超过 1 项且整体报错时，逐项隔离重试，避免单个异常项连累整批正常项
                    for entry in active_group {
                        if entry.cancel_flag.load(Ordering::Acquire) {
                            update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                                s.state = "cancelled".to_string();
                                s.source_deleted = false;
                                s.status_text = "已取消 · 源文件安全保留".to_string();
                                s.error =
                                    Some("任务已被用户取消（源盘文件已安全保留）".to_string());
                            })
                            .await;
                            continue;
                        }
                        let single_started = Instant::now();
                        match move_entries(
                            &control_client,
                            &base_url,
                            &token,
                            &src_dir,
                            &clean_dst_dir,
                            vec![entry.item.name.clone()],
                        )
                        .await
                        {
                            Ok(()) => {
                                let elapsed_str =
                                    format_fast_move_elapsed(single_started.elapsed());
                                succeeded_src_dirs.insert(src_dir.clone());
                                completed_updates.push(CompletedFastMove {
                                    job_id: entry.job_id,
                                    is_dir: entry.item.is_dir,
                                    rename_to: None,
                                    target_root_path: join_cloud_path(
                                        &clean_dst_dir,
                                        &entry.item.name,
                                    ),
                                    status_text: format!("同盘秒移完成 · 耗时 {elapsed_str}"),
                                });
                            }
                            Err(single_err) => {
                                let diag = format_diagnostic_error(&single_err);
                                update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                                    s.state = "failed".to_string();
                                    s.progress = 0.0;
                                    s.source_deleted = false;
                                    s.status_text = "同盘移动失败 · 源文件安全保留".to_string();
                                    s.error = Some(diag);
                                })
                                .await;
                            }
                        }
                    }
                }
            }
        }
    }

    // 3B. 有同名冲突项：按 conflict_policy（跳过 / 自动重命名 / 覆盖）执行
    let mut src_names_cache: HashMap<String, HashSet<String>> = HashMap::new();

    for (entry, existing_exact_name, existing_is_dir) in conflict_items {
        if entry.cancel_flag.load(Ordering::Acquire) {
            update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                s.state = "cancelled".to_string();
                s.source_deleted = false;
                s.status_text = "已取消 · 源文件安全保留".to_string();
                s.error = Some("任务已被用户取消（源盘文件已安全保留）".to_string());
            })
            .await;
            continue;
        }

        match conflict_policy {
            ConflictPolicy::Skip => {
                update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                    s.state = "skipped".to_string();
                    s.progress = 100.0;
                    s.source_deleted = false;
                    s.status_text = "已跳过同名项（源盘原文件已保留）".to_string();
                    s.error = None;
                })
                .await;
            }
            ConflictPolicy::Rename => {
                // 懒加载 1 次源目录顶层列表，确保重命名新名同时避开目标目录与源目录现有名称
                let src_existing = if let Some(cached) = src_names_cache.get(&entry.item.src_dir) {
                    cached.clone()
                } else {
                    let set: HashSet<String> = list_directory(
                        &control_client,
                        &base_url,
                        &token,
                        &entry.item.src_dir,
                        true,
                    )
                    .await
                    .map(|l| {
                        l.items
                            .into_iter()
                            .map(|e| e.name.trim().to_ascii_lowercase())
                            .collect()
                    })
                    .unwrap_or_default();
                    src_names_cache.insert(entry.item.src_dir.clone(), set.clone());
                    set
                };

                let mut combined_lower: HashSet<String> = existing_lower
                    .iter()
                    .chain(src_existing.iter())
                    .cloned()
                    .collect();

                let new_name = match compute_non_conflicting_name(
                    &entry.item.name,
                    &mut combined_lower,
                    entry.item.is_dir,
                ) {
                    Ok((name, _)) => name,
                    Err(e) => {
                        update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                            s.state = "failed".to_string();
                            s.progress = 0.0;
                            s.source_deleted = false;
                            s.status_text = "自动重命名计算失败 · 源文件安全保留".to_string();
                            s.error = Some(e);
                        })
                        .await;
                        continue;
                    }
                };

                let new_lower = new_name.trim().to_ascii_lowercase();
                existing_lower.insert(new_lower.clone());
                if let Some(src_set) = src_names_cache.get_mut(&entry.item.src_dir) {
                    src_set.insert(new_lower);
                }

                if entry.cancel_flag.load(Ordering::Acquire) {
                    update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                        s.state = "cancelled".to_string();
                        s.source_deleted = false;
                        s.status_text = "已取消 · 源文件安全保留".to_string();
                        s.error = Some("任务已被用户取消（源盘文件已安全保留）".to_string());
                    })
                    .await;
                    continue;
                }

                let started_at = Instant::now();
                // 1) 先对源项调用 POST /api/fs/rename 改名
                if let Err(rn_err) = rename_entry(
                    &control_client,
                    &base_url,
                    &token,
                    &entry.item.full_path,
                    &new_name,
                )
                .await
                {
                    let diag = format_diagnostic_error(&rn_err);
                    update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                        s.state = "failed".to_string();
                        s.progress = 0.0;
                        s.source_deleted = false;
                        s.status_text = "同盘重命名失败 · 源文件安全保留".to_string();
                        s.error = Some(diag);
                    })
                    .await;
                    continue;
                }

                // 2) 再调用 POST /api/fs/move 移入 dstDir；若 move 失败则自动将源项 rename 回原名保证原子安全
                match move_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &entry.item.src_dir,
                    &clean_dst_dir,
                    vec![new_name.clone()],
                )
                .await
                {
                    Ok(()) => {
                        let elapsed_str = format_fast_move_elapsed(started_at.elapsed());
                        succeeded_src_dirs.insert(entry.item.src_dir.clone());
                        completed_updates.push(CompletedFastMove {
                            job_id: entry.job_id,
                            is_dir: entry.item.is_dir,
                            rename_to: Some(new_name.clone()),
                            target_root_path: join_cloud_path(&clean_dst_dir, &new_name),
                            status_text: format!(
                                "同盘秒移（重命名为「{new_name}」）· 耗时 {elapsed_str}"
                            ),
                        });
                    }
                    Err(mv_err) => {
                        let renamed_src_path = join_cloud_path(&entry.item.src_dir, &new_name);
                        let rollback_res = rename_entry(
                            &control_client,
                            &base_url,
                            &token,
                            &renamed_src_path,
                            &entry.item.name,
                        )
                        .await;
                        let diag_mv = format_diagnostic_error(&mv_err);
                        let err_msg = match rollback_res {
                            Ok(()) => format!(
                                "同盘移动失败（已自动将源项还原为原名「{}」）: {diag_mv}",
                                entry.item.name
                            ),
                            Err(rb_err) => format!(
                                "同盘移动失败: {diag_mv}；源项已临时改名为「{new_name}」且还原原名失败: {}",
                                format_diagnostic_error(&rb_err)
                            ),
                        };
                        update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                            s.state = "failed".to_string();
                            s.progress = 0.0;
                            s.source_deleted = false;
                            s.status_text = "同盘移动失败 · 已自动回滚源名称".to_string();
                            s.error = Some(err_msg);
                        })
                        .await;
                    }
                }
            }
            ConflictPolicy::Overwrite => {
                // 严禁直接删除目标文件夹（防止误删目标文件夹内原有其他文件）
                if existing_is_dir {
                    update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                        s.state = "failed".to_string();
                        s.progress = 0.0;
                        s.source_deleted = false;
                        s.status_text = "目标同名文件夹无法直接覆盖 · 源安全".to_string();
                        s.error = Some(format!(
                            "目标目录已存在同名文件夹「{existing_exact_name}」，为防止误删文件夹内原有文件，禁止直接覆盖文件夹；请改用「自动重命名」或「跳过」"
                        ));
                    })
                    .await;
                    continue;
                }

                // 仅当目标冲突项为单文件时：先删除目标目录中的该同名文件（绝不动源盘），再调用 POST /api/fs/move
                let started_at = Instant::now();
                if let Err(rm_err) = remove_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &clean_dst_dir,
                    vec![existing_exact_name.clone()],
                )
                .await
                {
                    let diag = format_diagnostic_error(&rm_err);
                    update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                        s.state = "failed".to_string();
                        s.progress = 0.0;
                        s.source_deleted = false;
                        s.status_text = "清理目标同名文件失败 · 源文件安全保留".to_string();
                        s.error = Some(diag);
                    })
                    .await;
                    continue;
                }

                match move_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &entry.item.src_dir,
                    &clean_dst_dir,
                    vec![entry.item.name.clone()],
                )
                .await
                {
                    Ok(()) => {
                        let elapsed_str = format_fast_move_elapsed(started_at.elapsed());
                        succeeded_src_dirs.insert(entry.item.src_dir.clone());
                        completed_updates.push(CompletedFastMove {
                            job_id: entry.job_id,
                            is_dir: entry.item.is_dir,
                            rename_to: None,
                            target_root_path: join_cloud_path(&clean_dst_dir, &entry.item.name),
                            status_text: format!("同盘秒移（覆盖同名文件）· 耗时 {elapsed_str}"),
                        });
                    }
                    Err(mv_err) => {
                        let diag = format_diagnostic_error(&mv_err);
                        update_job_and_emit(&entry.job_id, app.as_ref(), true, |s| {
                            s.state = "failed".to_string();
                            s.progress = 0.0;
                            s.source_deleted = false;
                            s.status_text = "同盘移动失败 · 源文件安全保留".to_string();
                            s.error = Some(diag);
                        })
                        .await;
                    }
                }
            }
        }
    }

    // 4. 刷新目标目录 OpenList 缓存（refresh: true），推送 100% 完成态，并异步刷新源目录缓存
    //    注意：绝对不对同盘 fs/move 调用源盘 fs/remove！
    if !completed_updates.is_empty() {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            list_directory(&control_client, &base_url, &token, &clean_dst_dir, true),
        )
        .await;

        for done in completed_updates {
            update_job_and_emit(&done.job_id, app.as_ref(), true, |s| {
                s.state = "completed".to_string();
                s.progress = 100.0;
                s.files_done = if done.is_dir { 0 } else { 1 };
                s.files_total = if done.is_dir { 0 } else { 1 };
                s.files_failed = 0;
                s.verified_files = 0;
                s.source_deleted = false;
                s.same_drive_fast_move = true;
                s.circuit_broken = false;
                s.mismatch_details.clear();
                s.error = None;
                s.rename_to = done.rename_to;
                s.target_root_path = done.target_root_path;
                s.status_text = done.status_text;
            })
            .await;
        }

        // 异步以 refresh: true 刷新涉及的源目录 OpenList 缓存，避免切回源目录出现已移走项残影
        let src_dirs_to_refresh: Vec<String> = succeeded_src_dirs
            .into_iter()
            .filter(|d| d != &clean_dst_dir)
            .collect();
        if !src_dirs_to_refresh.is_empty() {
            tokio::spawn(async move {
                for src_dir in src_dirs_to_refresh {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(4),
                        list_directory(&control_client, &base_url, &token, &src_dir, true),
                    )
                    .await;
                }
            });
        }
    }
}

/// 非阻塞启动一批云端 Copy/Move 任务（自动按同盘/跨盘分流，立即返回初始快照，绝不阻塞 UI 主线程）
pub async fn start_cloud_copy_jobs(
    transfer_engine: &Arc<TransferEngine>,
    dst_dir: String,
    items: Vec<CloudStagingEntryInput>,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
    app: Option<AppHandle>,
) -> Result<Vec<CloudCopyJobSnapshot>, String> {
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let cached_mounts = resolve_mount_paths_for_routing(transfer_engine).await;
    let now = now_unix_ms();
    let mut created_snapshots: Vec<CloudCopyJobSnapshot> = Vec::new();
    let mut same_drive_batch: Vec<FastMoveCandidate> = Vec::new();
    let mut cross_drive_list: Vec<(CloudCopyJobSnapshot, CloudStagingEntryInput, Arc<AtomicBool>)> =
        Vec::new();

    {
        let mut store = job_store().lock().await;
        for (idx, item) in items.into_iter().enumerate() {
            let clean_src = match validate_mounted_cloud_dir(&item.src_dir) {
                Ok(s) => s,
                Err(e) => {
                    let job_id = format!("cgj_{now}_{idx}_{:04x}", rand::random::<u16>());
                    let snap = CloudCopyJobSnapshot {
                        job_id: job_id.clone(),
                        staging_item_id: item.id.clone(),
                        name: item.name.clone(),
                        provider: item.provider.clone(),
                        src_dir: item.src_dir.clone(),
                        full_path: item.full_path.clone(),
                        dst_dir: clean_dst_dir.clone(),
                        target_root_path: join_cloud_path(&clean_dst_dir, &item.name),
                        rename_to: None,
                        size: item.size,
                        is_dir: item.is_dir,
                        operation,
                        conflict_policy,
                        state: "failed".to_string(),
                        progress: 0.0,
                        speed_bps: 0,
                        status_text: "路径校验失败 · 源安全".to_string(),
                        error: Some(e),
                        files_done: 0,
                        files_total: if item.is_dir { 0 } else { 1 },
                        files_failed: 1,
                        verified_files: 0,
                        source_deleted: false,
                        same_drive_fast_move: false,
                        circuit_broken: false,
                        mismatch_details: Vec::new(),
                        created_at: now + idx as u64,
                    };
                    store.insert(
                        job_id,
                        CloudCopyJobRuntime {
                            snapshot: snap.clone(),
                            cancel_flag: Arc::new(AtomicBool::new(false)),
                            last_emit_ms: now,
                        },
                    );
                    created_snapshots.push(snap);
                    continue;
                }
            };

            let full_path = join_cloud_path(&clean_src, &item.name);
            let is_fast_move = operation == TransferOperation::Move
                && is_same_drive_move_eligible(
                    &clean_src,
                    &full_path,
                    &clean_dst_dir,
                    &cached_mounts,
                );

            let job_id = format!("cgj_{now}_{idx}_{:04x}", rand::random::<u16>());
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let snap = CloudCopyJobSnapshot {
                job_id: job_id.clone(),
                staging_item_id: item.id.clone(),
                name: item.name.clone(),
                provider: item.provider.clone(),
                src_dir: clean_src.clone(),
                full_path: full_path.clone(),
                dst_dir: clean_dst_dir.clone(),
                target_root_path: join_cloud_path(&clean_dst_dir, &item.name),
                rename_to: None,
                size: item.size,
                is_dir: item.is_dir,
                operation,
                conflict_policy,
                state: if is_fast_move {
                    "running".to_string()
                } else if item.is_dir {
                    "scanning".to_string()
                } else {
                    "queued".to_string()
                },
                progress: 0.0,
                speed_bps: 0,
                status_text: if is_fast_move {
                    "正在执行同盘秒移...".to_string()
                } else if item.is_dir {
                    "正在后台展开目录结构...".to_string()
                } else {
                    "正在排队提交跨盘任务...".to_string()
                },
                error: None,
                files_done: 0,
                files_total: if item.is_dir { 0 } else { 1 },
                files_failed: 0,
                verified_files: 0,
                source_deleted: false,
                same_drive_fast_move: is_fast_move,
                circuit_broken: false,
                mismatch_details: Vec::new(),
                created_at: now + idx as u64,
            };

            let normalized_item = CloudStagingEntryInput {
                src_dir: clean_src,
                full_path,
                ..item
            };

            store.insert(
                job_id.clone(),
                CloudCopyJobRuntime {
                    snapshot: snap.clone(),
                    cancel_flag: cancel_flag.clone(),
                    last_emit_ms: now,
                },
            );
            created_snapshots.push(snap.clone());
            if is_fast_move {
                same_drive_batch.push(FastMoveCandidate {
                    job_id,
                    item: normalized_item,
                    cancel_flag,
                });
            } else {
                cross_drive_list.push((snap, normalized_item, cancel_flag));
            }
        }
    }

    // 分流 1：同盘移动（mode === 'move' && isSameDrive）走 OpenList 原生 POST /api/fs/move 秒移快车道
    if !same_drive_batch.is_empty() {
        let te = transfer_engine.clone();
        let dst = clean_dst_dir.clone();
        let ah = app.clone();
        tokio::spawn(async move {
            run_same_drive_fast_move_batch(same_drive_batch, te, dst, conflict_policy, ah).await;
        });
    }

    // 分流 2：跨盘移动及复制任务，严格保留原有子文件展开复制 + verify_before_remove 双端对账链路
    for (snap, item, cancel_flag) in cross_drive_list {
        let te = transfer_engine.clone();
        let dst = clean_dst_dir.clone();
        let ah = app.clone();
        let jid = snap.job_id.clone();

        tokio::spawn(async move {
            if item.is_dir {
                run_folder_cloud_copy_job(
                    jid,
                    te,
                    item,
                    dst,
                    operation,
                    conflict_policy,
                    None,
                    cancel_flag,
                    ah,
                )
                .await;
            } else {
                run_single_file_cloud_copy_job(
                    jid,
                    te,
                    item,
                    dst,
                    operation,
                    conflict_policy,
                    cancel_flag,
                    ah,
                )
                .await;
            }
        });
    }

    Ok(created_snapshots)
}

/// 针对失败/部分未校验通过的任务，一键重试（同盘移动走原生秒移，跨盘任务复用同一目标根路径仅补传未完成项）
pub async fn retry_cloud_copy_job(
    transfer_engine: &Arc<TransferEngine>,
    job_id: String,
    app: Option<AppHandle>,
) -> Result<CloudCopyJobSnapshot, String> {
    let cached_mounts = resolve_mount_paths_for_routing(transfer_engine).await;
    let (
        item,
        dst_dir,
        operation,
        conflict_policy,
        existing_target_root,
        is_fast_move,
        cancel_flag,
        snap,
    ) = {
        let mut store = job_store().lock().await;
        let Some(rt) = store.get_mut(&job_id) else {
            return Err("未找到对应的云端任务记录".to_string());
        };
        if !is_terminal_job_state(&rt.snapshot.state) {
            return Ok(rt.snapshot.clone());
        }

        let clean_src = validate_mounted_cloud_dir(&rt.snapshot.src_dir)
            .unwrap_or_else(|_| normalize_cloud_path(&rt.snapshot.src_dir));
        let clean_dst = validate_mounted_cloud_dir(&rt.snapshot.dst_dir)
            .unwrap_or_else(|_| normalize_cloud_path(&rt.snapshot.dst_dir));
        let full_path = join_cloud_path(&clean_src, &rt.snapshot.name);
        let fast_move = rt.snapshot.operation == TransferOperation::Move
            && is_same_drive_move_eligible(&clean_src, &full_path, &clean_dst, &cached_mounts);

        let new_cancel = Arc::new(AtomicBool::new(false));
        rt.cancel_flag = new_cancel.clone();
        rt.snapshot.same_drive_fast_move = fast_move;
        rt.snapshot.state = if fast_move {
            "running".to_string()
        } else if rt.snapshot.is_dir {
            "scanning".to_string()
        } else {
            "queued".to_string()
        };
        rt.snapshot.error = None;
        rt.snapshot.speed_bps = 0;
        rt.snapshot.circuit_broken = false;
        rt.snapshot.mismatch_details.clear();
        rt.snapshot.status_text = if fast_move {
            "正在重试同盘秒移...".to_string()
        } else if rt.snapshot.is_dir {
            "正在核对未完成子文件并准备补传...".to_string()
        } else {
            "正在重新提交跨盘任务...".to_string()
        };
        rt.last_emit_ms = now_unix_ms();

        let s = rt.snapshot.clone();
        let item = CloudStagingEntryInput {
            id: s.staging_item_id.clone(),
            provider: s.provider.clone(),
            src_dir: clean_src,
            name: s.name.clone(),
            full_path,
            size: s.size,
            is_dir: s.is_dir,
        };
        (
            item,
            clean_dst,
            s.operation,
            s.conflict_policy,
            Some(s.target_root_path.clone()),
            fast_move,
            new_cancel,
            s,
        )
    };

    if let Some(handle) = &app {
        let _ = handle.emit("cloud-copy-job-updated", &snap);
    }

    let te = transfer_engine.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        if is_fast_move {
            run_same_drive_fast_move_batch(
                vec![FastMoveCandidate {
                    job_id: jid,
                    item,
                    cancel_flag,
                }],
                te,
                dst_dir,
                conflict_policy,
                app,
            )
            .await;
        } else if item.is_dir {
            run_folder_cloud_copy_job(
                jid,
                te,
                item,
                dst_dir,
                operation,
                conflict_policy,
                existing_target_root,
                cancel_flag,
                app,
            )
            .await;
        } else {
            run_single_file_cloud_copy_job(
                jid,
                te,
                item,
                dst_dir,
                operation,
                conflict_policy,
                cancel_flag,
                app,
            )
            .await;
        }
    });

    Ok(snap)
}

/// 取消正在执行的跨盘/同盘任务（立即终止后续调度，绝不触发任何 fs/remove 删源）
pub async fn cancel_cloud_copy_job(
    job_id: String,
    app: Option<AppHandle>,
) -> Result<Option<CloudCopyJobSnapshot>, String> {
    let mut updated: Option<CloudCopyJobSnapshot> = None;
    {
        let mut store = job_store().lock().await;
        if let Some(rt) = store.get_mut(&job_id) {
            rt.cancel_flag.store(true, Ordering::SeqCst);
            if !is_terminal_job_state(&rt.snapshot.state) {
                rt.snapshot.speed_bps = 0;
                rt.snapshot.status_text = "正在安全取消（源盘文件完好保留）...".to_string();
                updated = Some(rt.snapshot.clone());
            }
        }
    }
    if let (Some(handle), Some(snap)) = (app, &updated) {
        let _ = handle.emit("cloud-copy-job-updated", snap);
    }
    Ok(updated)
}

/// 获取全部跨盘异步任务快照（按创建时间倒序）
pub async fn list_cloud_copy_jobs() -> Vec<CloudCopyJobSnapshot> {
    let store = job_store().lock().await;
    let mut list: Vec<CloudCopyJobSnapshot> =
        store.values().map(|rt| rt.snapshot.clone()).collect();
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    list
}

/// 移除单条已结束的跨盘任务记录
pub async fn dismiss_cloud_copy_job(job_id: String) -> Result<(), String> {
    let mut store = job_store().lock().await;
    if let Some(rt) = store.get(&job_id) {
        if !is_terminal_job_state(&rt.snapshot.state) {
            return Err("任务正在执行中，请先取消后再移除".to_string());
        }
    }
    store.remove(&job_id);
    Ok(())
}

/// 清理全部已完成/已跳过/已取消的跨盘任务记录
pub async fn clear_finished_cloud_copy_jobs() -> usize {
    let mut store = job_store().lock().await;
    let before = store.len();
    store.retain(|_, rt| {
        !matches!(
            rt.snapshot.state.as_str(),
            "completed" | "skipped" | "cancelled"
        )
    });
    before.saturating_sub(store.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_target_folder_triggers_red_circuit_breaker() {
        let mut src = CloudTreeSnapshot::default();
        src.dirs.insert("花絮".to_string());
        src.files.insert("第01集.mkv".to_string(), 4_200_000_000);
        src.files.insert("第02集.mkv".to_string(), 4_350_000_000);

        let dst = CloudTreeSnapshot::default(); // 目标是空壳文件夹！

        let report = compare_cloud_trees(&src, &dst);
        assert!(!report.matched);
        assert!(report.empty_dst_circuit_break);
        assert_eq!(report.dst_total_items, 0);
        assert!(report.summary_message.contains("目标文件夹为空"));
        assert!(report.summary_message.contains("已保留源盘原文件"));
    }

    #[test]
    fn test_missing_or_size_mismatch_blocks_source_removal() {
        let mut src = CloudTreeSnapshot::default();
        src.files.insert("ep01.mkv".to_string(), 1024);
        src.files.insert("ep02.mkv".to_string(), 2048);
        src.files.insert("sub/ep03.mkv".to_string(), 4096);
        src.dirs.insert("sub".to_string());

        // 场景 A：缺 1 个文件 + 1 个文件大小不对
        let mut dst = CloudTreeSnapshot::default();
        dst.dirs.insert("sub".to_string());
        dst.files.insert("ep01.mkv".to_string(), 1024);
        dst.files.insert("ep02.mkv".to_string(), 512); // 截断残缺

        let report = compare_cloud_trees(&src, &dst);
        assert!(!report.matched);
        assert!(!report.empty_dst_circuit_break);
        assert_eq!(report.verified_files, 1);
        assert_eq!(report.failed_files, 2);
        assert!(report.summary_message.contains("共 3 个文件"));
        assert!(report.summary_message.contains("其中 2 个未校验通过"));
        assert!(report.summary_message.contains("已安全保留源文件夹"));

        // 场景 B：目标文件为 0 字节
        let mut dst_zero = dst.clone();
        dst_zero.files.insert("ep02.mkv".to_string(), 2048);
        dst_zero.files.insert("sub/ep03.mkv".to_string(), 0);
        let report_zero = compare_cloud_trees(&src, &dst_zero);
        assert!(!report_zero.matched);
        assert_eq!(report_zero.verified_files, 2);
        assert_eq!(report_zero.failed_files, 1);
    }

    #[test]
    fn test_exact_1_to_1_tree_match_passes_verification() {
        let mut src = CloudTreeSnapshot::default();
        src.dirs.insert("S01".to_string());
        src.files.insert("S01/01.mkv".to_string(), 5_000_000_000);
        src.files.insert("S01/02.mkv".to_string(), 4_800_000_000);
        src.files.insert("poster.jpg".to_string(), 120_345);

        let dst = src.clone();
        let report = compare_cloud_trees(&src, &dst);
        assert!(report.matched);
        assert!(!report.empty_dst_circuit_break);
        assert_eq!(report.verified_files, 3);
        assert_eq!(report.failed_files, 0);
    }

    #[test]
    fn test_single_file_verification_blocks_zero_and_mismatch() {
        let r_missing = compare_single_file("a.mkv", 1000, None);
        assert!(!r_missing.matched);
        assert!(r_missing.empty_dst_circuit_break);

        let r_zero = compare_single_file("a.mkv", 1000, Some((false, 0)));
        assert!(!r_zero.matched);
        assert!(r_zero.summary_message.contains("0 字节"));

        let r_diff = compare_single_file("a.mkv", 1000, Some((false, 999)));
        assert!(!r_diff.matched);

        let r_ok = compare_single_file("a.mkv", 1000, Some((false, 1000)));
        assert!(r_ok.matched);
        assert_eq!(r_ok.verified_files, 1);
    }

    #[test]
    fn test_openlist_subtree_task_matcher() {
        assert!(openlist_task_belongs_to_subtree(
            "copy [/aliyun](/电视剧 动漫/三国演义 (1994) 4K/第01集.mkv) to [/quark](/电视剧/三国演义 (1994) 4K)",
            "/aliyun/电视剧 动漫/三国演义 (1994) 4K",
            "/quark/电视剧/三国演义 (1994) 4K"
        ));
        assert!(!openlist_task_belongs_to_subtree(
            "copy [/aliyun](/其他目录/a.mp4) to [/quark](/电影)",
            "/aliyun/电视剧 动漫/三国演义 (1994) 4K",
            "/quark/电视剧/三国演义 (1994) 4K"
        ));
    }

    #[test]
    fn test_get_mount_root_and_is_same_drive_basic_and_longest_prefix() {
        let mounts = vec![
            "/aliyun".to_string(),
            "/quark".to_string(),
            "/gdrive".to_string(),
            "/drives/aliyun_work".to_string(),
            "/drives/aliyun_personal".to_string(),
            "/aliyun/sub_mount".to_string(),
        ];

        // 规范化与基础同盘判定
        assert_eq!(get_mount_root("/aliyun/study/", &mounts), Some("/aliyun".to_string()));
        assert_eq!(get_mount_root("aliyun", &mounts), Some("/aliyun".to_string()));
        assert_eq!(get_mount_root("/", &mounts), None);
        assert!(is_same_drive("/aliyun/study", "/aliyun", &mounts));
        assert!(is_same_drive("/aliyun/study/", "/aliyun/archive/", &mounts));
        assert!(!is_same_drive("/aliyun/study", "/quark/study", &mounts));
        assert!(!is_same_drive("/", "/", &mounts));

        // 最长挂载前缀匹配：多级挂载不误判同盘
        assert_eq!(
            get_mount_root("/drives/aliyun_work/docs", &mounts),
            Some("/drives/aliyun_work".to_string())
        );
        assert_eq!(
            get_mount_root("/drives/aliyun_personal/docs", &mounts),
            Some("/drives/aliyun_personal".to_string())
        );
        assert!(!is_same_drive(
            "/drives/aliyun_work/docs",
            "/drives/aliyun_personal/docs",
            &mounts
        ));
        assert!(is_same_drive(
            "/drives/aliyun_work/a/b",
            "/drives/aliyun_work/c",
            &mounts
        ));

        // 嵌套挂载点区分
        assert_eq!(
            get_mount_root("/aliyun/sub_mount/files", &mounts),
            Some("/aliyun/sub_mount".to_string())
        );
        assert!(!is_same_drive("/aliyun/sub_mount/files", "/aliyun/other", &mounts));

        // 无缓存挂载点时自动回退至首段挂载根
        let empty: Vec<String> = Vec::new();
        assert!(is_same_drive("/aliyun/study/教材", "/aliyun", &empty));
        assert!(!is_same_drive("/aliyun/study", "/quark", &empty));
    }

    #[test]
    fn test_is_same_drive_move_eligible_blocks_nested_submount_folder() {
        let mounts = vec![
            "/aliyun".to_string(),
            "/aliyun/nested/subdrive".to_string(),
        ];
        // 正常同盘文件夹符合条件
        assert!(is_same_drive_move_eligible(
            "/aliyun/study",
            "/aliyun/study/教材",
            "/aliyun",
            &mounts
        ));
        // 包含嵌套子挂载点的父目录不允许走同盘直移
        assert!(!is_same_drive_move_eligible(
            "/aliyun",
            "/aliyun/nested",
            "/aliyun/target",
            &mounts
        ));
        // 嵌套子挂载点自身也不允许走同盘直移
        assert!(!is_same_drive_move_eligible(
            "/aliyun/nested",
            "/aliyun/nested/subdrive",
            "/aliyun/target",
            &mounts
        ));
    }

    #[test]
    fn test_local_and_computer_mount_isolation_and_same_drive_move() {
        let mounts = vec![
            "/aliyun".to_string(),
            "/quark".to_string(),
            "/gdrive".to_string(),
            "/local".to_string(),
            "/computer".to_string(),
        ];
        assert!(is_same_drive_move_eligible(
            "/local/Documents",
            "/local/Documents/scan.pdf",
            "/local/Archive",
            &mounts
        ));
        assert!(is_same_drive_move_eligible(
            "/computer/Work",
            "/computer/Work/report.pdf",
            "/computer/Done",
            &mounts
        ));
        assert!(!is_same_drive(
            "/local/Documents/scan.pdf",
            "/computer/Work",
            &mounts
        ));
        assert!(!is_same_drive(
            "/local/Documents/scan.pdf",
            "/aliyun/Inbox",
            &mounts
        ));
        assert!(!is_same_drive(
            "/computer/Work/report.pdf",
            "/quark/Backup",
            &mounts
        ));
    }

    #[test]
    fn test_same_drive_illegal_path_detection() {
        assert_eq!(
            validate_same_drive_move_paths("/aliyun/study", "教材", true, "/aliyun/study/"),
            SameDrivePathCheck::SameDir
        );
        assert_eq!(
            validate_same_drive_move_paths("/aliyun/study", "教材", true, "/aliyun/study/教材"),
            SameDrivePathCheck::IntoSelfSubdir
        );
        assert_eq!(
            validate_same_drive_move_paths(
                "/aliyun/study",
                "教材",
                true,
                "/aliyun/study/教材/第一章"
            ),
            SameDrivePathCheck::IntoSelfSubdir
        );
        // 前缀相似但非子目录应放行（例如 `教材2` 不是 `教材` 的子目录）
        assert_eq!(
            validate_same_drive_move_paths("/aliyun/study", "教材", true, "/aliyun/study/教材2"),
            SameDrivePathCheck::Ok
        );
        assert_eq!(
            validate_same_drive_move_paths("/aliyun/study", "教材", true, "/aliyun"),
            SameDrivePathCheck::Ok
        );
    }

    #[test]
    fn test_format_fast_move_elapsed() {
        assert_eq!(format_fast_move_elapsed(Duration::from_millis(185)), "185ms");
        assert_eq!(format_fast_move_elapsed(Duration::from_millis(1250)), "1.25s");
    }

    #[test]
    fn test_aliyun_to_quark_routes_via_clean_direct_stream_and_fallback_classifier() {
        assert!(needs_rust_direct_stream_copy(
            "/aliyun/示例 视频/样片",
            "/quark/示例/样片"
        ));
        assert!(needs_rust_direct_stream_copy("/gdrive/movies", "/quark/视频"));
        assert!(needs_rust_direct_stream_copy(
            "/computer/示例盘/Example Files/Reports/note",
            "/local/Download"
        ));
        assert!(needs_rust_direct_stream_copy(
            "/computer/示例盘/资料",
            "/aliyun/备份"
        ));
        assert!(!needs_rust_direct_stream_copy("/computer/示例盘/a", "/computer/示例盘/b"));
        assert!(!needs_rust_direct_stream_copy("/quark/a", "/quark/b"));
        assert!(!needs_rust_direct_stream_copy("/quark/a", "/aliyun/b"));

        assert!(should_fallback_to_rust_stream("invalid file [sha1 非法]"));
        assert!(should_fallback_to_rust_stream(
            "temporary capacity unavailable; timed out waiting for callback admission"
        ));
        assert!(!should_fallback_to_rust_stream("目标网盘空间不足 (insufficient quota)"));
    }
}
