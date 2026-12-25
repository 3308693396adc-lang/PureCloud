use crate::cloud_export::{
    sanitize_cross_cloud_name, try_prepare_special_cloud_source, PreparedSpecialSource,
};
use crate::fs_ops::{
    encode_cloud_path_for_url, join_cloud_path, list_directory, make_directory,
    normalize_cloud_path, remove_entries,
};
use crate::openlist::OpenListManager;
use crate::storage::{percent_encode_component, CloudDriveKind};
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{Mutex, watch};

/// 单个流式传输任务的内存环形缓冲区上限：升级为 32 MB 高吞吐流水线缓冲，消除多路并发与跨洋分片停等引发的背压降速
const RING_BUFFER_MAX_BYTES: usize = 32 * 1024 * 1024;
/// 大文件启用 HTTP Range + 分片断点续传的阈值（12 MB）
const MULTIPART_THRESHOLD_BYTES: u64 = 12 * 1024 * 1024;

static TASK_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TransferOperation {
    Copy,
    Move,
}

pub use crate::config::ConflictPolicy;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferTaskState {
    Queued,
    Transferring,
    Verifying,
    Paused,
    Completed,
    Skipped,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoIngestStage {
    Downloading,
    Processing,
    Uploading,
    DownloadingSubtitles,
    SavingSubtitles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSignal {
    Running,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasketInputItem {
    pub name: String,
    pub full_path: String,
    pub size: u64,
    pub is_dir: bool,
    pub drive_kind: CloudDriveKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferTaskItem {
    pub id: String,
    pub name: String,
    pub src_path: String,
    pub dst_dir: String,
    pub dst_full_path: String,
    pub is_dir: bool,
    pub src_drive: CloudDriveKind,
    pub operation: TransferOperation,
    pub conflict_policy: ConflictPolicy,
    pub state: TransferTaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_ingest_stage: Option<VideoIngestStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_subtitle_notice: Option<String>,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub speed_bps: u64,
    pub verified: bool,
    pub source_deleted: bool,
    pub sha256_hex: Option<String>,
    pub error: Option<String>,
    pub sub_files_done: usize,
    pub sub_files_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferQueueSnapshot {
    pub concurrency_limit: usize,
    pub active_count: usize,
    pub total_speed_bps: u64,
    pub tasks: Vec<TransferTaskItem>,
}

/// 分片级、目录级与 Google Drive 原生会话级断点续传检查点（仅保存在内存中）
#[derive(Debug, Clone, Default)]
struct ResumeCheckpoint {
    /// OpenList 分片会话 ID（用于大文件跨连接续传）
    upload_id: Option<String>,
    chunk_size: u64,
    next_chunk_index: u64,
    completed_bytes: u64,
    /// Google Drive 原生 HTTP/1.1 Resumable Upload 会话 URI 与目标文件名（支持暂停秒断让位后原地续传）
    gdrive_session_uri: Option<String>,
    gdrive_resolved_name: Option<String>,
    /// 文件夹任务中已校验完成的子文件相对路径集合
    completed_rel_files: Vec<String>,
    /// 文件夹任务中已完成的真实传输字节数（兼容在线文档导出后体积与占位值不同的场景）
    completed_actual_bytes: u64,
    /// 文件夹任务中导出格式体积与源端占位体积的累计差值
    size_delta_total: i64,
}

enum SingleFileTransferResult {
    Transferred {
        actual_dst_full_path: String,
        expected_verify_bytes: u64,
        uploaded_bytes: u64,
        sha256_hex: Option<String>,
    },
    SkippedByConflict,
}

// ============================================================================
// 固定上限内存环形缓冲区 (Memory Ring Buffer) —— 边下边传、背压限流、零磁盘写入
// ============================================================================

struct RingInner {
    queue: VecDeque<Bytes>,
    buffered_bytes: usize,
    closed: bool,
    reader_dropped: bool,
    error: Option<String>,
    reader_waker: Option<Waker>,
    writer_waker: Option<Waker>,
}

#[derive(Clone)]
pub struct MemoryRingBuffer {
    inner: Arc<StdMutex<RingInner>>,
    max_bytes: usize,
}

pub struct RingReaderStream {
    ring: MemoryRingBuffer,
}

impl MemoryRingBuffer {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(RingInner {
                queue: VecDeque::with_capacity(32),
                buffered_bytes: 0,
                closed: false,
                reader_dropped: false,
                error: None,
                reader_waker: None,
                writer_waker: None,
            })),
            max_bytes,
        }
    }

    pub async fn push(&self, chunk: Bytes) -> Result<(), String> {
        if chunk.is_empty() {
            return Ok(());
        }
        let mut pending = Some(chunk);
        futures_util::future::poll_fn(|cx| {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref err) = guard.error {
                return Poll::Ready(Err(err.clone()));
            }
            if guard.closed || guard.reader_dropped {
                return Poll::Ready(Err(
                    "目标网盘上传接收通道已提前断开（请检查网盘连接状态后重试）".to_string(),
                ));
            }
            let needed = pending.as_ref().map(|b| b.len()).unwrap_or(0);
            if guard.buffered_bytes == 0 || guard.buffered_bytes + needed <= self.max_bytes {
                if let Some(c) = pending.take() {
                    guard.buffered_bytes += c.len();
                    guard.queue.push_back(c);
                }
                let waker = guard.reader_waker.take();
                drop(guard);
                if let Some(w) = waker {
                    w.wake();
                }
                return Poll::Ready(Ok(()));
            }
            guard.writer_waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    pub async fn finish(&self) {
        let (rw, ww) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            (guard.reader_waker.take(), guard.writer_waker.take())
        };
        if let Some(w) = rw {
            w.wake();
        }
        if let Some(w) = ww {
            w.wake();
        }
    }

    pub fn abort_sync(&self, reason: String) {
        let (rw, ww) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.error.is_none() {
                guard.error = Some(reason);
            }
            guard.closed = true;
            (guard.reader_waker.take(), guard.writer_waker.take())
        };
        if let Some(w) = rw {
            w.wake();
        }
        if let Some(w) = ww {
            w.wake();
        }
    }

    pub async fn abort(&self, reason: String) {
        self.abort_sync(reason);
    }

    pub fn into_reader_stream(self) -> RingReaderStream {
        RingReaderStream { ring: self }
    }
}

impl futures_util::Stream for RingReaderStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut guard = self.ring.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = guard.error {
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                err.clone(),
            ))));
        }
        if let Some(chunk) = guard.queue.pop_front() {
            guard.buffered_bytes = guard.buffered_bytes.saturating_sub(chunk.len());
            let waker = guard.writer_waker.take();
            drop(guard);
            if let Some(w) = waker {
                w.wake();
            }
            return Poll::Ready(Some(Ok(chunk)));
        }
        if guard.closed {
            return Poll::Ready(None);
        }
        guard.reader_waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for RingReaderStream {
    fn drop(&mut self) {
        let waker = {
            let mut guard = self.ring.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.reader_dropped = true;
            guard.writer_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

// ============================================================================
// 跨盘流式传输调度器 (TransferEngine) & 外部受控入盘任务扩展接口
// ============================================================================

pub trait ExternalJobRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    >;
}

struct InternalTaskEntry {
    item: TransferTaskItem,
    ctrl_tx: watch::Sender<ControlSignal>,
    ctrl_rx: watch::Receiver<ControlSignal>,
    checkpoint: ResumeCheckpoint,
    worker_running: bool,
    generation: u64,
    worker_abort: Option<tokio::task::AbortHandle>,
    external_runner: Option<Arc<dyn ExternalJobRunner>>,
}

#[derive(Clone)]
pub struct TransferEngine {
    concurrency_limit: Arc<AtomicUsize>,
    tasks: Arc<Mutex<Vec<String>>>,
    registry: Arc<Mutex<HashMap<String, InternalTaskEntry>>>,
    ol_manager: Arc<Mutex<OpenListManager>>,
    app_handle: Option<AppHandle>,
    epoch: Instant,
    last_progress_emit_ms: Arc<AtomicU64>,
}

fn state_display_priority(state: TransferTaskState) -> u8 {
    match state {
        TransferTaskState::Transferring | TransferTaskState::Verifying => 0,
        TransferTaskState::Queued => 1,
        TransferTaskState::Paused | TransferTaskState::Failed => 2,
        TransferTaskState::Completed
        | TransferTaskState::Skipped
        | TransferTaskState::Cancelled => 3,
    }
}

impl TransferEngine {
    pub fn new(ol_manager: Arc<Mutex<OpenListManager>>, concurrency_limit: usize) -> Self {
        let cap = concurrency_limit.clamp(1, crate::fast_transfer::MAX_USER_CONCURRENCY);
        Self {
            concurrency_limit: Arc::new(AtomicUsize::new(cap)),
            tasks: Arc::new(Mutex::new(Vec::new())),
            registry: Arc::new(Mutex::new(HashMap::new())),
            ol_manager,
            app_handle: None,
            epoch: Instant::now(),
            last_progress_emit_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn clone_for_progress(&self) -> Arc<Self> {
        Arc::new(self.clone())
    }

    pub fn bind_app_handle(&mut self, handle: AppHandle) {
        self.app_handle = Some(handle);
    }

    pub async fn set_concurrency_limit(
        self: &Arc<Self>,
        limit: usize,
    ) -> Result<TransferQueueSnapshot, String> {
        let cap = limit.clamp(1, crate::fast_transfer::MAX_USER_CONCURRENCY);
        self.concurrency_limit.store(cap, Ordering::SeqCst);
        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    pub async fn get_gdrive_session_checkpoint(&self, task_id: &str) -> Option<(String, String)> {
        let reg = self.registry.lock().await;
        let entry = reg.get(task_id)?;
        let uri = entry.checkpoint.gdrive_session_uri.clone()?;
        let name = entry.checkpoint.gdrive_resolved_name.clone()?;
        Some((uri, name))
    }

    pub async fn set_gdrive_session_checkpoint(
        &self,
        task_id: &str,
        session_uri: String,
        resolved_name: String,
    ) {
        let mut reg = self.registry.lock().await;
        if let Some(entry) = reg.get_mut(task_id) {
            entry.checkpoint.gdrive_session_uri = Some(session_uri);
            entry.checkpoint.gdrive_resolved_name = Some(resolved_name);
        }
    }

    pub async fn clear_gdrive_session_checkpoint(&self, task_id: &str) {
        let mut reg = self.registry.lock().await;
        if let Some(entry) = reg.get_mut(task_id) {
            entry.checkpoint.gdrive_session_uri = None;
            entry.checkpoint.gdrive_resolved_name = None;
        }
    }

    async fn cleanup_task_temp_dirs(&self, task_id: &str) {
        let temp_root = {
            let mgr = self.ol_manager.lock().await;
            mgr.paths.temp_dir.clone()
        };
        for prefix in ["vid_job_", "native_job_", "local_job_", "archive_job_"] {
            let candidate = temp_root.join(format!("{prefix}{task_id}"));
            if candidate.exists() {
                let _ = tokio::fs::remove_dir_all(&candidate).await;
            }
        }
    }

    pub async fn snapshot(&self) -> TransferQueueSnapshot {
        let order = self.tasks.lock().await.clone();
        let reg = self.registry.lock().await;

        let mut list = Vec::with_capacity(order.len());
        let mut active_count = 0usize;
        let mut total_speed_bps = 0u64;

        for id in &order {
            if let Some(entry) = reg.get(id) {
                if matches!(
                    entry.item.state,
                    TransferTaskState::Transferring | TransferTaskState::Verifying
                ) {
                    active_count += 1;
                    total_speed_bps += entry.item.speed_bps;
                }
                list.push(entry.item.clone());
            }
        }

        // 智能稳定分层展示：活跃传输中置顶 -> 排队中 -> 已暂停/失败 -> 已完成，杜绝活跃任务沉底看不见
        list.sort_by_key(|it| state_display_priority(it.state));

        TransferQueueSnapshot {
            concurrency_limit: self.concurrency_limit.load(Ordering::Relaxed),
            active_count,
            total_speed_bps,
            tasks: list,
        }
    }

    /// 检查当前是否存在正在排队、流式传输或字节校验中的活跃任务（用于保护传输中途不重启内核或卸载存储）
    pub async fn has_active_transfers(&self) -> bool {
        let reg = self.registry.lock().await;
        reg.values().any(|entry| {
            matches!(
                entry.item.state,
                TransferTaskState::Queued
                    | TransferTaskState::Transferring
                    | TransferTaskState::Verifying
            )
        })
    }

    async fn emit_snapshot(&self) {
        if let Some(ref app) = self.app_handle {
            let now_ms = self.epoch.elapsed().as_millis() as u64;
            self.last_progress_emit_ms.store(now_ms, Ordering::Relaxed);
            let snap = self.snapshot().await;
            let _ = app.emit("transfer-queue-updated", &snap);
        }
    }

    /// 流式传输分块进度按 120ms 全局原子节流批量推送，杜绝多并发高频 IPC 阻塞 UI 120Hz 渲染
    async fn emit_progress_throttled(&self) {
        if self.app_handle.is_none() {
            return;
        }
        let now_ms = self.epoch.elapsed().as_millis() as u64;
        let prev_ms = self.last_progress_emit_ms.load(Ordering::Relaxed);
        if prev_ms != 0 && now_ms.saturating_sub(prev_ms) < 120 {
            return;
        }
        if self
            .last_progress_emit_ms
            .compare_exchange(prev_ms, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            let snap = self.snapshot().await;
            if let Some(ref app) = self.app_handle {
                let _ = app.emit("transfer-queue-updated", &snap);
            }
        }
    }

    /// 中央确定性并发调度器：只要当前运行中槽位 `< concurrency_limit`，立即按 FIFO 顺序拉起未暂停的 `Queued` 任务
    fn schedule_available_slots<'a>(
        self: &'a Arc<Self>,
    ) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let cap = self.concurrency_limit.load(Ordering::SeqCst).max(1);
            let order = self.tasks.lock().await.clone();
            let mut reg = self.registry.lock().await;

            let mut running_now = reg.values().filter(|e| e.worker_running).count();
            if running_now >= cap {
                return;
            }

            // `order` 最新入队在索引 0，因此 `order.iter().rev()` 为严格 FIFO 先来先服务顺序
            let candidate_ids: Vec<String> = order
                .iter()
                .rev()
                .filter(|id| {
                    reg.get(*id)
                        .map(|e| !e.worker_running && e.item.state == TransferTaskState::Queued)
                        .unwrap_or(false)
                })
                .cloned()
                .collect();

            for tid in candidate_ids {
                if running_now >= cap {
                    break;
                }
                if let Some(entry) = reg.get_mut(&tid) {
                    let (tx, rx) = watch::channel(ControlSignal::Running);
                    entry.ctrl_tx = tx;
                    entry.ctrl_rx = rx.clone();
                    entry.worker_running = true;
                    entry.generation = entry.generation.wrapping_add(1);
                    entry.item.state = TransferTaskState::Transferring;
                    entry.item.error = None;

                    let my_gen = entry.generation;
                    let task_meta = entry.item.clone();
                    let ext_runner = entry.external_runner.clone();
                    let engine_clone = self.clone();
                    let tid_clone = tid.clone();

                    let join_handle = tokio::spawn(async move {
                        engine_clone
                            .run_dispatched_worker(tid_clone, my_gen, task_meta, rx, ext_runner)
                            .await;
                    });
                    entry.worker_abort = Some(join_handle.abort_handle());
                    running_now += 1;
                }
            }
        })
    }

    pub async fn enqueue_batch(
        self: &Arc<Self>,
        items: Vec<BasketInputItem>,
        target_dir: String,
        operation: TransferOperation,
        conflict_policy: ConflictPolicy,
    ) -> Result<TransferQueueSnapshot, String> {
        let clean_dst = normalize_cloud_path(&target_dir);
        if clean_dst == "/" {
            return Err("请先进入具体的目标网盘目录（如 /aliyun、/quark 或 /gdrive）再执行转移".to_string());
        }

        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;

            for src in items {
                let clean_src = normalize_cloud_path(&src.full_path);
                let safe_name = sanitize_cross_cloud_name(&src.name);
                let planned_dst = join_cloud_path(&clean_dst, &safe_name);

                // 防止将目录移动/复制到其自身或子目录内
                if clean_src == planned_dst
                    || (src.is_dir && planned_dst.starts_with(&format!("{clean_src}/")))
                {
                    return Err(format!(
                        "目标目录不能是源项自身或其子目录: {} -> {}",
                        clean_src, planned_dst
                    ));
                }

                let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
                let task_id = format!("tx_{seq}");
                let (ctrl_tx, ctrl_rx) = watch::channel(ControlSignal::Running);

                let task_item = TransferTaskItem {
                    id: task_id.clone(),
                    name: safe_name,
                    src_path: clean_src,
                    dst_dir: clean_dst.clone(),
                    dst_full_path: planned_dst,
                    is_dir: src.is_dir,
                    src_drive: src.drive_kind,
                    operation,
                    conflict_policy,
                    state: TransferTaskState::Queued,
                    video_ingest_stage: None,
                    video_subtitle_notice: None,
                    total_bytes: src.size,
                    transferred_bytes: 0,
                    speed_bps: 0,
                    verified: false,
                    source_deleted: false,
                    sha256_hex: None,
                    error: None,
                    sub_files_done: 0,
                    sub_files_total: if src.is_dir { 0 } else { 1 },
                };

                order.insert(0, task_id.clone());
                reg.insert(
                    task_id,
                    InternalTaskEntry {
                        item: task_item,
                        ctrl_tx,
                        ctrl_rx,
                        checkpoint: ResumeCheckpoint::default(),
                        worker_running: false,
                        generation: 0,
                        worker_abort: None,
                        external_runner: None,
                    },
                );
            }
        }

        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    /// 将外部分享跨盘转存或主流学习视频流式入盘任务统一纳入 TransferEngine 调度与底部 TransferBasket 展示
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_external_job(
        self: &Arc<Self>,
        display_name: String,
        src_label: String,
        target_dir: String,
        src_drive: CloudDriveKind,
        estimated_bytes: u64,
        is_dir: bool,
        sub_files_total: usize,
        conflict_policy: ConflictPolicy,
        runner: Arc<dyn ExternalJobRunner>,
    ) -> Result<(String, TransferQueueSnapshot), String> {
        let clean_dst = normalize_cloud_path(&target_dir);
        if clean_dst == "/" {
            return Err("请先选择具体的目标网盘目录（如 /quark、/aliyun 或 /gdrive）".to_string());
        }
        let safe_name = sanitize_cross_cloud_name(&display_name);
        let planned_dst = join_cloud_path(&clean_dst, &safe_name);

        let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
        let task_id = format!("tx_{seq}");
        let (ctrl_tx, ctrl_rx) = watch::channel(ControlSignal::Running);

        let task_item = TransferTaskItem {
            id: task_id.clone(),
            name: safe_name,
            src_path: src_label,
            dst_dir: clean_dst,
            dst_full_path: planned_dst,
            is_dir,
            src_drive,
            operation: TransferOperation::Copy,
            conflict_policy,
            state: TransferTaskState::Queued,
            video_ingest_stage: None,
            video_subtitle_notice: None,
            total_bytes: estimated_bytes,
            transferred_bytes: 0,
            speed_bps: 0,
            verified: false,
            source_deleted: false,
            sha256_hex: None,
            error: None,
            sub_files_done: 0,
            sub_files_total: sub_files_total.max(1),
        };

        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;
            order.insert(0, task_id.clone());
            reg.insert(
                task_id.clone(),
                InternalTaskEntry {
                    item: task_item,
                    ctrl_tx,
                    ctrl_rx,
                    checkpoint: ResumeCheckpoint::default(),
                    worker_running: false,
                    generation: 0,
                    worker_abort: None,
                    external_runner: Some(runner),
                },
            );
        }

        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok((task_id, self.snapshot().await))
    }

    /// 将桌面拖拽、系统文件选择器或移动端分块暂存的本地文件/文件夹批量送入高速流式传输队列
    pub async fn enqueue_local_upload_paths(
        self: &Arc<Self>,
        raw_paths: Vec<String>,
        target_dir: String,
        conflict_policy: ConflictPolicy,
        move_temp_into_job_sandbox: bool,
    ) -> Result<TransferQueueSnapshot, String> {
        let clean_dst = normalize_cloud_path(&target_dir);
        if clean_dst == "/" {
            return Err(
                "请先进入具体的目标网盘目录（如 /quark、/aliyun 或 /gdrive）再上传文件".to_string(),
            );
        }
        if raw_paths.is_empty() {
            return Ok(self.snapshot().await);
        }

        let (data_dir, temp_dir) = {
            let mgr = self.ol_manager.lock().await;
            (mgr.paths.data_dir.clone(), mgr.paths.temp_dir.clone())
        };

        let mut prepared_entries = Vec::with_capacity(raw_paths.len());
        for raw in raw_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = resolve_local_upload_entry(
                trimmed,
                &data_dir,
                !move_temp_into_job_sandbox,
            )
            .await?;
            prepared_entries.push(resolved);
        }

        if prepared_entries.is_empty() {
            return Err("未识别到有效的本地待上传文件或文件夹".to_string());
        }

        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;

            for (mut effective_path, display_name, is_dir, file_size) in prepared_entries {
                let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
                let task_id = format!("tx_{seq}");

                if move_temp_into_job_sandbox && !is_dir {
                    let job_dir = temp_dir.join(format!("local_job_{task_id}"));
                    tokio::fs::create_dir_all(&job_dir)
                        .await
                        .map_err(|e| format!("创建上传暂存沙箱失败: {e}"))?;
                    let sandboxed_file = job_dir.join(&display_name);
                    if tokio::fs::rename(&effective_path, &sandboxed_file)
                        .await
                        .is_err()
                    {
                        tokio::fs::copy(&effective_path, &sandboxed_file)
                            .await
                            .map_err(|e| format!("迁移上传暂存文件失败: {e}"))?;
                        let _ = tokio::fs::remove_file(&effective_path).await;
                    }
                    effective_path = sandboxed_file;
                }

                let safe_name = sanitize_cross_cloud_name(&display_name);
                let planned_dst = join_cloud_path(&clean_dst, &safe_name);
                let (ctrl_tx, ctrl_rx) = watch::channel(ControlSignal::Running);

                let runner = Arc::new(LocalPathUploadRunner {
                    local_path: effective_path.clone(),
                    is_dir,
                    display_name: safe_name.clone(),
                    dst_dir: clean_dst.clone(),
                    conflict_policy,
                });

                let task_item = TransferTaskItem {
                    id: task_id.clone(),
                    name: safe_name,
                    src_path: format!("local://{}", effective_path.to_string_lossy()),
                    dst_dir: clean_dst.clone(),
                    dst_full_path: planned_dst,
                    is_dir,
                    src_drive: CloudDriveKind::Other,
                    operation: TransferOperation::Copy,
                    conflict_policy,
                    state: TransferTaskState::Queued,
                    video_ingest_stage: None,
                    video_subtitle_notice: None,
                    total_bytes: file_size,
                    transferred_bytes: 0,
                    speed_bps: 0,
                    verified: false,
                    source_deleted: false,
                    sha256_hex: None,
                    error: None,
                    sub_files_done: 0,
                    sub_files_total: if is_dir { 0 } else { 1 },
                };

                order.insert(0, task_id.clone());
                reg.insert(
                    task_id,
                    InternalTaskEntry {
                        item: task_item,
                        ctrl_tx,
                        ctrl_rx,
                        checkpoint: ResumeCheckpoint::default(),
                        worker_running: false,
                        generation: 0,
                        worker_abort: None,
                        external_runner: Some(runner),
                    },
                );
            }
        }

        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    /// 抢占式即时让位暂停：0ms 释放并发槽位并自动调度队列中下一个未暂停任务，绝不占槽位空等！
    pub async fn pause_task(self: &Arc<Self>, task_id: &str) -> Result<TransferQueueSnapshot, String> {
        let mut stale_abort = None;
        {
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get_mut(task_id) {
                if matches!(
                    entry.item.state,
                    TransferTaskState::Queued
                        | TransferTaskState::Transferring
                        | TransferTaskState::Verifying
                ) {
                    let _ = entry.ctrl_tx.send(ControlSignal::Paused);
                    entry.item.state = TransferTaskState::Paused;
                    entry.item.speed_bps = 0;
                    entry.worker_running = false;
                    entry.generation = entry.generation.wrapping_add(1);
                    stale_abort = entry.worker_abort.take();
                }
            }
        }

        // 给子任务 90ms 宽限期优雅杀死子进程（如 yt-dlp）并刷盘 .part 断点，随后强制终止旧协程释放连接
        if let Some(ab) = stale_abort {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(90)).await;
                ab.abort();
            });
        }

        // 当场立即拉起下一个排队中的未暂停任务！
        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    pub async fn resume_task(self: &Arc<Self>, task_id: &str) -> Result<TransferQueueSnapshot, String> {
        let mut resumed = false;
        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get_mut(task_id) {
                if entry.item.state == TransferTaskState::Paused {
                    entry.item.state = TransferTaskState::Queued;
                    entry.item.error = None;
                    entry.item.speed_bps = 0;
                    entry.worker_running = false;
                    resumed = true;

                    // 将主动点击恢复的任务置入 FIFO 队首，若有空位可立即开跑
                    if let Some(pos) = order.iter().position(|x| x == task_id) {
                        let id = order.remove(pos);
                        order.push(id);
                    }
                }
            }
        }

        if resumed {
            self.schedule_available_slots().await;
        }
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    pub async fn cancel_task(self: &Arc<Self>, task_id: &str) -> Result<TransferQueueSnapshot, String> {
        let mut stale_abort = None;
        {
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get_mut(task_id) {
                if !matches!(
                    entry.item.state,
                    TransferTaskState::Completed
                        | TransferTaskState::Skipped
                        | TransferTaskState::Cancelled
                ) {
                    let _ = entry.ctrl_tx.send(ControlSignal::Cancelled);
                    entry.item.state = TransferTaskState::Cancelled;
                    entry.item.speed_bps = 0;
                    entry.worker_running = false;
                    entry.generation = entry.generation.wrapping_add(1);
                    stale_abort = entry.worker_abort.take();
                }
            }
        }

        let eng_clean = self.clone();
        let tid_clean = task_id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(90)).await;
            if let Some(ab) = stale_abort {
                ab.abort();
            }
            eng_clean.cleanup_task_temp_dirs(&tid_clean).await;
        });

        self.schedule_available_slots().await;
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    pub async fn retry_task(self: &Arc<Self>, task_id: &str) -> Result<TransferQueueSnapshot, String> {
        let mut should_schedule = false;
        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get_mut(task_id) {
                if matches!(
                    entry.item.state,
                    TransferTaskState::Failed | TransferTaskState::Cancelled
                ) && !entry.worker_running
                {
                    entry.item.state = TransferTaskState::Queued;
                    entry.item.error = None;
                    entry.item.speed_bps = 0;
                    should_schedule = true;

                    if let Some(pos) = order.iter().position(|x| x == task_id) {
                        let id = order.remove(pos);
                        order.push(id);
                    }
                }
            }
        }
        if should_schedule {
            self.schedule_available_slots().await;
        }
        self.emit_snapshot().await;
        Ok(self.snapshot().await)
    }

    pub async fn clear_finished(&self) -> TransferQueueSnapshot {
        let mut removed_ids = Vec::new();
        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;
            order.retain(|id| {
                if let Some(e) = reg.get(id) {
                    let done = matches!(
                        e.item.state,
                        TransferTaskState::Completed
                            | TransferTaskState::Skipped
                            | TransferTaskState::Cancelled
                    );
                    if done {
                        removed_ids.push(id.clone());
                        reg.remove(id);
                        return false;
                    }
                }
                true
            });
        }
        for rid in removed_ids {
            self.cleanup_task_temp_dirs(&rid).await;
        }
        self.emit_snapshot().await;
        self.snapshot().await
    }

    pub async fn remove_single_finished_task(&self, task_id: &str) {
        let mut removed = false;
        {
            let mut order = self.tasks.lock().await;
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get(task_id) {
                if !entry.worker_running
                    && matches!(
                        entry.item.state,
                        TransferTaskState::Completed | TransferTaskState::Skipped
                    )
                {
                    reg.remove(task_id);
                    order.retain(|id| id != task_id);
                    removed = true;
                }
            }
        }
        if removed {
            self.cleanup_task_temp_dirs(task_id).await;
            self.emit_snapshot().await;
        }
    }

    async fn get_http_ctx(
        &self,
    ) -> Result<(reqwest::Client, String, String, Option<String>), String> {
        let mut mgr = self.ol_manager.lock().await;
        let (_, base_url, token) = mgr.client_and_credentials().await?;
        let effective_proxy = mgr.resolved_proxy.effective_proxy.clone();
        // 复用全局高并发本机回环 HTTP 连接池（64 连接 + tcp_nodelay，消除重复建连与慢启动）
        let stream_client = crate::fast_transfer::pooled_local_loopback_client()?;
        Ok((stream_client, base_url, token, effective_proxy))
    }

    async fn run_dispatched_worker(
        self: Arc<Self>,
        task_id: String,
        my_gen: u64,
        task_meta: TransferTaskItem,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
        ext_runner: Option<Arc<dyn ExternalJobRunner>>,
    ) {
        self.emit_snapshot().await;

        let outcome = if let Some(runner) = ext_runner {
            runner.run(&self, &task_id, ctrl_rx).await
        } else if task_meta.is_dir {
            self.execute_folder_task(&task_id, &task_meta, &mut ctrl_rx)
                .await
        } else {
            self.execute_single_file_task(&task_id, &task_meta, &mut ctrl_rx)
                .await
        };

        let mut should_clean_temp = false;
        let mut should_auto_clear = false;
        let mut slot_freed = false;
        {
            let mut reg = self.registry.lock().await;
            if let Some(entry) = reg.get_mut(&task_id) {
                // 严格校验代数：若该协程已被抢占式暂停/取消提前剥夺了所有权，绝不覆盖新状态！
                if entry.generation == my_gen {
                    entry.worker_running = false;
                    entry.worker_abort = None;
                    entry.item.speed_bps = 0;
                    slot_freed = true;
                    match outcome {
                        Ok(final_state) => {
                            entry.item.state = final_state;
                            if matches!(
                                final_state,
                                TransferTaskState::Completed
                                    | TransferTaskState::Skipped
                                    | TransferTaskState::Cancelled
                            ) {
                                should_clean_temp = true;
                            }
                            if matches!(
                                final_state,
                                TransferTaskState::Completed | TransferTaskState::Skipped
                            ) && entry.item.video_subtitle_notice.is_none() {
                                should_auto_clear = true;
                            }
                        }
                        Err(err_msg) => {
                            if err_msg == "__PAUSED__" {
                                entry.item.state = TransferTaskState::Paused;
                            } else if err_msg == "__CANCELLED__" {
                                entry.item.state = TransferTaskState::Cancelled;
                                should_clean_temp = true;
                            } else {
                                entry.item.state = TransferTaskState::Failed;
                                entry.item.error = Some(err_msg);
                            }
                        }
                    }
                }
            }
        }

        if should_clean_temp {
            self.cleanup_task_temp_dirs(&task_id).await;
        }
        if slot_freed {
            self.schedule_available_slots().await;
            self.emit_snapshot().await;
            if should_auto_clear {
                let auto_clear_on = {
                    let mgr = self.ol_manager.lock().await;
                    mgr.config.auto_clear_completed
                };
                if auto_clear_on {
                    let eng_clean = self.clone();
                    let tid_clean = task_id.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                        eng_clean.remove_single_finished_task(&tid_clean).await;
                    });
                }
            }
        }
    }

    /// 根据冲突策略决定最终目标文件路径；返回 `None` 表示按 `Skip` 跳过
    async fn resolve_target_conflict(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        dst_dir: &str,
        desired_name: &str,
        policy: ConflictPolicy,
    ) -> Result<Option<String>, String> {
        let dir_listing = list_directory(client, base_url, token, dst_dir, true).await?;
        let exists = dir_listing
            .items
            .iter()
            .any(|i| i.name.eq_ignore_ascii_case(desired_name));

        if !exists {
            return Ok(Some(join_cloud_path(dst_dir, desired_name)));
        }

        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Overwrite => {
                // 先移除旧同名项以确保各网盘驱动均能干净覆盖
                let _ = remove_entries(
                    client,
                    base_url,
                    token,
                    dst_dir,
                    vec![desired_name.to_string()],
                )
                .await;
                Ok(Some(join_cloud_path(dst_dir, desired_name)))
            }
            ConflictPolicy::Rename => {
                let (stem, ext) = match desired_name.rsplit_once('.') {
                    Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
                    _ => (desired_name.to_string(), String::new()),
                };
                for idx in 1..=999 {
                    let candidate = format!("{stem} ({idx}){ext}");
                    let clash = dir_listing
                        .items
                        .iter()
                        .any(|i| i.name.eq_ignore_ascii_case(&candidate));
                    if !clash {
                        return Ok(Some(join_cloud_path(dst_dir, &candidate)));
                    }
                }
                Err("同名文件数量超过自动重命名上限".to_string())
            }
        }
    }

    /// 查询源端或目标端单个文件最新元数据 `(size, sign)`
    async fn query_remote_file_meta(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        full_path: &str,
    ) -> Result<(u64, String), String> {
        let clean = normalize_cloud_path(full_path);
        let resp = client
            .post(format!("{base_url}/api/fs/get"))
            .header("Authorization", token)
            .json(&json!({ "path": clean, "password": "" }))
            .send()
            .await
            .map_err(|e| format!("查询文件信息失败 ({clean}): {e}"))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析文件元数据失败: {e}"))?;

        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("文件不存在");
            return Err(format!("文件元数据校验失败 ({code}): {msg}"));
        }

        let size = body
            .pointer("/data/size")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let sign = body
            .pointer("/data/sign")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        Ok((size, sign))
    }

    /// 执行单个文件的跨盘边下边传 + 特殊云端格式自动导出 + 断点续传 + 目标大小强校验 + Move 安全删源
    async fn execute_single_file_task(
        &self,
        task_id: &str,
        meta: &TransferTaskItem,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<TransferTaskState, String> {
        let (client, base_url, token, effective_proxy) = self.get_http_ctx().await?;

        // 1. 核实源端真实大小与签名
        let (src_size, src_sign) = self
            .query_remote_file_meta(&client, &base_url, &token, &meta.src_path)
            .await?;

        // 检查是否有未完成的断点续传会话，若无则执行冲突检测
        let existing_uid = {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                e.item.total_bytes = src_size;
                e.checkpoint.upload_id.clone()
            } else {
                None
            }
        };

        let resolved_dst_path = if existing_uid.is_some() {
            let reg = self.registry.lock().await;
            reg.get(task_id)
                .map(|e| e.item.dst_full_path.clone())
                .unwrap_or_else(|| meta.dst_full_path.clone())
        } else {
            match self
                .resolve_target_conflict(
                    &client,
                    &base_url,
                    &token,
                    &meta.dst_dir,
                    &meta.name,
                    meta.conflict_policy,
                )
                .await?
            {
                Some(p) => {
                    let mut reg = self.registry.lock().await;
                    if let Some(e) = reg.get_mut(task_id) {
                        e.item.dst_full_path = p.clone();
                    }
                    p
                }
                None => {
                    // Skip 模式：安全跳过，Move 模式下也绝不删除源文件
                    return Ok(TransferTaskState::Skipped);
                }
            }
        };

        // 2. 执行零落盘流式传输（支持常规二进制直传 + 大文件断点续传 + Google Docs/Sheets/Slides/Shortcut 全格式自动转换）
        let outcome = if src_size >= MULTIPART_THRESHOLD_BYTES {
            self.transfer_file_resumable_chunks(
                task_id,
                &client,
                &base_url,
                &token,
                effective_proxy.as_deref(),
                &meta.src_path,
                &src_sign,
                src_size,
                &resolved_dst_path,
                meta.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?
        } else {
            self.transfer_file_via_memory_ring(
                task_id,
                &client,
                &base_url,
                &token,
                effective_proxy.as_deref(),
                &meta.src_path,
                &src_sign,
                src_size,
                &resolved_dst_path,
                meta.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?
        };

        let (actual_dst_path, expected_size, uploaded_bytes, sha256_hex) = match outcome {
            SingleFileTransferResult::SkippedByConflict => {
                return Ok(TransferTaskState::Skipped);
            }
            SingleFileTransferResult::Transferred {
                actual_dst_full_path,
                expected_verify_bytes,
                uploaded_bytes,
                sha256_hex,
            } => (
                actual_dst_full_path,
                expected_verify_bytes,
                uploaded_bytes,
                sha256_hex,
            ),
        };

        // 3. 目标端强一致性大小核验（强制穿透缓存）
        {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                e.item.state = TransferTaskState::Verifying;
                e.item.speed_bps = 0;
                e.item.dst_full_path = actual_dst_path.clone();
                e.item.total_bytes = expected_size;
                e.item.sha256_hex = sha256_hex;
            }
        }
        self.emit_snapshot().await;

        if uploaded_bytes != expected_size {
            return Err(format!(
                "流传输字节数不完整：已传 {uploaded_bytes} B != 预期 {expected_size} B（源端已受保护未删除）"
            ));
        }

        let dst_parent = parent_cloud_dir(&actual_dst_path);
        let _ = list_directory(&client, &base_url, &token, &dst_parent, true).await;
        let (remote_dst_size, _) = self
            .query_remote_file_meta(&client, &base_url, &token, &actual_dst_path)
            .await?;

        if remote_dst_size != expected_size {
            return Err(format!(
                "目标端校验大小不一致：目标端 {remote_dst_size} B != 预期 {expected_size} B，已中止删除源端文件！"
            ));
        }

        // 4. 校验 100% 一致后，若为 Move 模式才安全删除源文件
        let mut deleted_src = false;
        if meta.operation == TransferOperation::Move {
            let src_parent = parent_cloud_dir(&meta.src_path);
            let src_name = file_name_of_cloud_path(&meta.src_path);
            remove_entries(&client, &base_url, &token, &src_parent, vec![src_name]).await?;
            deleted_src = true;
        }

        {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                e.item.transferred_bytes = expected_size;
                e.item.verified = true;
                e.item.source_deleted = deleted_src;
                e.item.sub_files_done = 1;
            }
        }

        Ok(TransferTaskState::Completed)
    }

    /// 递归文件夹跨网盘流式复制 / 安全移动（支持子目录非法字符清洗与任意云端特殊文档格式自动转换）
    async fn execute_folder_task(
        &self,
        task_id: &str,
        meta: &TransferTaskItem,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<TransferTaskState, String> {
        let (client, base_url, token, effective_proxy) = self.get_http_ctx().await?;

        // 1. 递归扫描源目录树，汇总全部子目录与子文件列表
        // bfs 保存 (src_rel_dir, safe_dst_rel_dir)
        let mut dirs_to_create: Vec<String> = vec![String::new()];
        // (src_rel_key, safe_dst_rel_path, src_full_path, size, sign)
        let mut files_plan: Vec<(String, String, String, u64, String)> = Vec::new();
        let mut bfs = VecDeque::new();
        bfs.push_back((String::new(), String::new()));

        while let Some((src_rel_dir, dst_rel_dir)) = bfs.pop_front() {
            check_abort_or_pause(ctrl_rx).await?;
            let current_src = if src_rel_dir.is_empty() {
                meta.src_path.clone()
            } else {
                join_cloud_path(&meta.src_path, &src_rel_dir)
            };

            let listing = list_directory(&client, &base_url, &token, &current_src, true).await?;
            for entry in listing.items {
                let child_src_rel = if src_rel_dir.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{src_rel_dir}/{}", entry.name)
                };
                let safe_entry_name = sanitize_cross_cloud_name(&entry.name);
                let child_dst_rel = if dst_rel_dir.is_empty() {
                    safe_entry_name
                } else {
                    format!("{dst_rel_dir}/{safe_entry_name}")
                };

                if entry.is_dir {
                    dirs_to_create.push(child_dst_rel.clone());
                    bfs.push_back((child_src_rel, child_dst_rel));
                } else {
                    files_plan.push((
                        child_src_rel,
                        child_dst_rel,
                        entry.full_path,
                        entry.size,
                        entry.sign,
                    ));
                }
            }
        }

        let initial_folder_bytes: u64 = files_plan.iter().map(|(_, _, _, sz, _)| *sz).sum();
        let total_files_count = files_plan.len();

        let (already_done_rels, mut cumulative_done_bytes) = {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                let adjusted_total =
                    (initial_folder_bytes as i64 + e.checkpoint.size_delta_total).max(0) as u64;
                e.item.total_bytes = adjusted_total;
                e.item.sub_files_total = total_files_count;
                let done_set = e.checkpoint.completed_rel_files.clone();
                let done_bytes = e.checkpoint.completed_actual_bytes;
                e.item.transferred_bytes = done_bytes;
                e.item.sub_files_done = done_set.len();
                (done_set, done_bytes)
            } else {
                (Vec::new(), 0u64)
            }
        };
        self.emit_snapshot().await;

        // 2. 在目标端按层级建立目录树
        let dst_root_folder = meta.dst_full_path.clone();
        for rel_d in &dirs_to_create {
            check_abort_or_pause(ctrl_rx).await?;
            let target_sub = if rel_d.is_empty() {
                dst_root_folder.clone()
            } else {
                join_cloud_path(&dst_root_folder, rel_d)
            };
            let _ = make_directory(&client, &base_url, &token, &target_sub).await;
        }

        // 3. 逐个流式传输（含特殊文档自动导出转换）并逐个强校验目标大小
        let mut any_skipped = false;
        for (src_rel_key, dst_rel_file, src_file_path, f_size, f_sign) in files_plan {
            if already_done_rels.contains(&src_rel_key) {
                continue;
            }
            check_abort_or_pause(ctrl_rx).await?;

            let desired_dst_full = join_cloud_path(&dst_root_folder, &dst_rel_file);
            let dst_parent = parent_cloud_dir(&desired_dst_full);
            let desired_name = file_name_of_cloud_path(&desired_dst_full);

            let resolved_file_dst = match self
                .resolve_target_conflict(
                    &client,
                    &base_url,
                    &token,
                    &dst_parent,
                    &desired_name,
                    meta.conflict_policy,
                )
                .await?
            {
                Some(p) => p,
                None => {
                    any_skipped = true;
                    continue;
                }
            };

            let outcome = self
                .transfer_file_via_memory_ring(
                    task_id,
                    &client,
                    &base_url,
                    &token,
                    effective_proxy.as_deref(),
                    &src_file_path,
                    &f_sign,
                    f_size,
                    &resolved_file_dst,
                    meta.conflict_policy,
                    cumulative_done_bytes,
                    ctrl_rx,
                )
                .await?;

            let (actual_file_dst, expected_sz, uploaded) = match outcome {
                SingleFileTransferResult::SkippedByConflict => {
                    any_skipped = true;
                    continue;
                }
                SingleFileTransferResult::Transferred {
                    actual_dst_full_path,
                    expected_verify_bytes,
                    uploaded_bytes,
                    ..
                } => (actual_dst_full_path, expected_verify_bytes, uploaded_bytes),
            };

            if uploaded != expected_sz {
                return Err(format!("子文件 {src_rel_key} 流式字节不匹配"));
            }

            let verify_parent = parent_cloud_dir(&actual_file_dst);
            let _ = list_directory(&client, &base_url, &token, &verify_parent, true).await;
            let (remote_sz, _) = self
                .query_remote_file_meta(&client, &base_url, &token, &actual_file_dst)
                .await?;
            if remote_sz != expected_sz {
                return Err(format!(
                    "子文件 {src_rel_key} 目标端校验大小不一致 ({remote_sz} != {expected_sz})，已中止删除源目录"
                ));
            }

            cumulative_done_bytes += expected_sz;
            let delta = expected_sz as i64 - f_size as i64;
            {
                let mut reg = self.registry.lock().await;
                if let Some(e) = reg.get_mut(task_id) {
                    e.checkpoint.completed_rel_files.push(src_rel_key);
                    e.checkpoint.completed_actual_bytes = cumulative_done_bytes;
                    if delta != 0 {
                        e.checkpoint.size_delta_total += delta;
                    }
                    e.item.transferred_bytes = cumulative_done_bytes;
                    e.item.sub_files_done = e.checkpoint.completed_rel_files.len();
                }
            }
            self.emit_snapshot().await;
        }

        // 4. 仅当文件夹内所有子文件 100% 全部传输且校验通过（无任何跳过）时，Move 模式才删除源文件夹
        let mut deleted_src = false;
        if meta.operation == TransferOperation::Move && !any_skipped {
            let src_parent = parent_cloud_dir(&meta.src_path);
            let src_folder_name = file_name_of_cloud_path(&meta.src_path);
            remove_entries(
                &client,
                &base_url,
                &token,
                &src_parent,
                vec![src_folder_name],
            )
            .await?;
            deleted_src = true;
        }

        {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                e.item.verified = true;
                e.item.source_deleted = deleted_src;
            }
        }

        Ok(TransferTaskState::Completed)
    }

    /// 核心方法 A：纯内存环形缓冲区（4 MB 上限，0 落盘）边下边传管道 + 云端特殊格式智能导出转换兜底
    #[allow(clippy::too_many_arguments)]
    async fn transfer_file_via_memory_ring(
        &self,
        task_id: &str,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        effective_proxy: Option<&str>,
        src_path: &str,
        src_sign: &str,
        file_size: u64,
        dst_full_path: &str,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<SingleFileTransferResult, String> {
        check_abort_or_pause(ctrl_rx).await?;

        let encoded_dst = format!("/{}", encode_cloud_path_for_url(dst_full_path));
        let put_url = format!("{base_url}/api/fs/put");

        // 0 字节空文件快速通道
        if file_size == 0 {
            let resp = client
                .put(&put_url)
                .header("Authorization", token)
                .header("File-Path", encoded_dst)
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", 0)
                .header("As-Task", "false")
                .body(Vec::<u8>::new())
                .send()
                .await
                .map_err(|e| format!("上传空文件失败: {e}"))?;
            let body: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析上传响应失败: {e}"))?;
            if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
                return Err(format!("上传空文件返回错误: {body}"));
            }
            return Ok(SingleFileTransferResult::Transferred {
                actual_dst_full_path: dst_full_path.to_string(),
                expected_verify_bytes: 0,
                uploaded_bytes: 0,
                sha256_hex: Some(hex_sha256_empty()),
            });
        }

        let encoded_src = encode_cloud_path_for_url(src_path);
        let dl_url = if src_sign.is_empty() {
            format!("{base_url}/d/{encoded_src}")
        } else {
            format!(
                "{base_url}/d/{encoded_src}?sign={}",
                percent_encode_component(src_sign)
            )
        };

        let dl_resp = client
            .get(&dl_url)
            .header("Authorization", token)
            .send()
            .await
            .map_err(|e| format!("打开源端下载流失败: {e}"))?;

        if !dl_resp.status().is_success() {
            let raw_status = dl_resp.status();
            // 自动切入云端原生非二进制格式转换与快捷方式解引用通道（.gdoc/.gsheet/.gslides/Shortcut/Abuse 等）
            match try_prepare_special_cloud_source(
                client,
                base_url,
                token,
                effective_proxy,
                src_path,
            )
            .await
            {
                Ok(Some(prepared)) => {
                    return self
                        .deliver_prepared_special_source(
                            task_id,
                            client,
                            base_url,
                            token,
                            prepared,
                            file_size,
                            dst_full_path,
                            conflict_policy,
                            base_progress_bytes,
                            ctrl_rx,
                        )
                        .await;
                }
                Ok(None) => {
                    return Err(format!("源端拒绝流读取: HTTP {raw_status}"));
                }
                Err(export_err) => {
                    return Err(format!(
                        "源端特殊格式转换未通过 (HTTP {raw_status}): {export_err}"
                    ));
                }
            }
        }

        let (uploaded, digest) = self
            .pipe_response_via_memory_ring(
                task_id,
                client,
                base_url,
                token,
                dl_resp,
                file_size,
                dst_full_path,
                base_progress_bytes,
                ctrl_rx,
            )
            .await?;

        Ok(SingleFileTransferResult::Transferred {
            actual_dst_full_path: dst_full_path.to_string(),
            expected_verify_bytes: file_size,
            uploaded_bytes: uploaded,
            sha256_hex: digest,
        })
    }

    /// 将特殊云端转换产物（如内存 `.docx`/`.xlsx`/`.pptx`/`.html` 或快捷方式真实大文件流）写入目标网盘
    #[allow(clippy::too_many_arguments)]
    async fn deliver_prepared_special_source(
        &self,
        task_id: &str,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        prepared: PreparedSpecialSource,
        placeholder_src_size: u64,
        planned_dst_full_path: &str,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<SingleFileTransferResult, String> {
        check_abort_or_pause(ctrl_rx).await?;

        let dst_parent = parent_cloud_dir(planned_dst_full_path);
        let planned_name = file_name_of_cloud_path(planned_dst_full_path);

        match prepared {
            PreparedSpecialSource::InMemoryConverted {
                final_file_name,
                bytes,
            } => {
                let final_dst_path = if final_file_name != planned_name {
                    match self
                        .resolve_target_conflict(
                            client,
                            base_url,
                            token,
                            &dst_parent,
                            &final_file_name,
                            conflict_policy,
                        )
                        .await?
                    {
                        Some(p) => p,
                        None => return Ok(SingleFileTransferResult::SkippedByConflict),
                    }
                } else {
                    planned_dst_full_path.to_string()
                };

                let actual_len = bytes.len() as u64;
                let sha256_hex = format!("{:x}", Sha256::digest(&bytes));

                {
                    let mut reg = self.registry.lock().await;
                    if let Some(e) = reg.get_mut(task_id) {
                        e.item.total_bytes = e
                            .item
                            .total_bytes
                            .saturating_sub(placeholder_src_size)
                            .saturating_add(actual_len);
                    }
                }
                self.emit_progress_throttled().await;

                let encoded_dst = format!("/{}", encode_cloud_path_for_url(&final_dst_path));
                let put_url = format!("{base_url}/api/fs/put");
                let resp = client
                    .put(&put_url)
                    .header("Authorization", token)
                    .header("File-Path", encoded_dst)
                    .header("Content-Type", "application/octet-stream")
                    .header("Content-Length", actual_len)
                    .header("As-Task", "false")
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| format!("写入导出转换文件失败: {e}"))?;

                let json_body: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("解析转换文件上传响应失败: {e}"))?;
                let code = json_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code != 200 {
                    let msg = json_body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("上传被拒绝");
                    return Err(format!("目标端写入转换文档失败 ({code}): {msg}"));
                }

                {
                    let mut reg = self.registry.lock().await;
                    if let Some(e) = reg.get_mut(task_id) {
                        e.item.transferred_bytes = base_progress_bytes + actual_len;
                    }
                }
                self.emit_progress_throttled().await;

                Ok(SingleFileTransferResult::Transferred {
                    actual_dst_full_path: final_dst_path,
                    expected_verify_bytes: actual_len,
                    uploaded_bytes: actual_len,
                    sha256_hex: Some(sha256_hex),
                })
            }
            PreparedSpecialSource::DirectBinaryStream {
                final_file_name,
                response,
                exact_size,
            } => {
                let final_dst_path = if final_file_name != planned_name {
                    match self
                        .resolve_target_conflict(
                            client,
                            base_url,
                            token,
                            &dst_parent,
                            &final_file_name,
                            conflict_policy,
                        )
                        .await?
                    {
                        Some(p) => p,
                        None => return Ok(SingleFileTransferResult::SkippedByConflict),
                    }
                } else {
                    planned_dst_full_path.to_string()
                };

                {
                    let mut reg = self.registry.lock().await;
                    if let Some(e) = reg.get_mut(task_id) {
                        e.item.total_bytes = e
                            .item
                            .total_bytes
                            .saturating_sub(placeholder_src_size)
                            .saturating_add(exact_size);
                    }
                }
                self.emit_progress_throttled().await;

                let (uploaded, digest) = self
                    .pipe_response_via_memory_ring(
                        task_id,
                        client,
                        base_url,
                        token,
                        response,
                        exact_size,
                        &final_dst_path,
                        base_progress_bytes,
                        ctrl_rx,
                    )
                    .await?;

                Ok(SingleFileTransferResult::Transferred {
                    actual_dst_full_path: final_dst_path,
                    expected_verify_bytes: exact_size,
                    uploaded_bytes: uploaded,
                    sha256_hex: digest,
                })
            }
        }
    }

    /// 通用 4MB 内存环形缓冲流式管道：消费任意 `reqwest::Response` 字节流并零落盘直传目标网盘
    #[allow(clippy::too_many_arguments)]
    async fn pipe_response_via_memory_ring(
        &self,
        task_id: &str,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        dl_resp: reqwest::Response,
        exact_file_size: u64,
        dst_full_path: &str,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<(u64, Option<String>), String> {
        let encoded_dst = format!("/{}", encode_cloud_path_for_url(dst_full_path));
        let put_url = format!("{base_url}/api/fs/put");

        let ring = MemoryRingBuffer::new(RING_BUFFER_MAX_BYTES);
        let reader_ring = ring.clone();
        let err_ring = ring.clone();

        // 启动目标端流式上传协程（直接消费内存环形缓冲区的异步 Stream）
        let up_client = client.clone();
        let up_token = token.to_string();
        let upload_fut = tokio::spawn(async move {
            let body_stream = reqwest::Body::wrap_stream(reader_ring.into_reader_stream());
            let resp = match up_client
                .put(&put_url)
                .header("Authorization", up_token)
                .header("File-Path", encoded_dst)
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", exact_file_size)
                .header("As-Task", "false")
                .body(body_stream)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let msg = format!("目标端流式上传中断: {e}");
                    err_ring.abort_sync(msg.clone());
                    return Err(msg);
                }
            };

            let json_body: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("解析目标端上传结果失败: {e}");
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
                let msg = format!("目标端写入失败 ({code}): {raw_msg}");
                err_ring.abort_sync(msg.clone());
                return Err(msg);
            }
            Ok(())
        });

        // 下载端从字节流读取（附带 45s 空闲读取超时防 5G 半开连接死挂）-> 计速 & SHA-256 -> 推入 4MB 内存环形缓冲
        let mut byte_stream = dl_resp.bytes_stream();
        let mut hasher = Sha256::new();
        let mut file_transferred = 0u64;
        let mut window_bytes = 0u64;
        let mut last_tick = Instant::now();

        loop {
            let next_opt = match tokio::time::timeout(Duration::from_secs(45), byte_stream.next()).await {
                Ok(opt) => opt,
                Err(_) => {
                    let msg = "读取源视频流空闲超时（45s 无数据返回，可能移动网络或代理节点切换），可点击重试".to_string();
                    ring.abort(msg.clone()).await;
                    upload_fut.abort();
                    return Err(msg);
                }
            };
            let Some(chunk_res) = next_opt else {
                break;
            };

            if let Err(ctrl_err) = wait_if_paused_or_cancelled(ctrl_rx, self, task_id).await {
                ring.abort(ctrl_err.clone()).await;
                upload_fut.abort();
                return Err(ctrl_err);
            }

            let chunk = match chunk_res {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("读取源流数据块异常: {e}");
                    ring.abort(msg.clone()).await;
                    upload_fut.abort();
                    return Err(msg);
                }
            };

            hasher.update(&chunk);
            let len = chunk.len() as u64;
            if let Err(push_err) = ring.push(chunk).await {
                let final_err = if let Ok(Ok(Err(up_err))) =
                    tokio::time::timeout(Duration::from_millis(200), upload_fut).await
                {
                    up_err
                } else {
                    push_err
                };
                return Err(final_err);
            }

            file_transferred += len;
            window_bytes += len;

            let elapsed = last_tick.elapsed();
            if elapsed >= Duration::from_millis(120) {
                let bps = ((window_bytes as f64) / elapsed.as_secs_f64()) as u64;
                {
                    let mut reg = self.registry.lock().await;
                    if let Some(e) = reg.get_mut(task_id) {
                        e.item.transferred_bytes = base_progress_bytes + file_transferred;
                        e.item.speed_bps = bps;
                    }
                }
                self.emit_progress_throttled().await;
                window_bytes = 0;
                last_tick = Instant::now();
            }
        }

        ring.finish().await;
        self.update_external_progress(
            task_id,
            None,
            Some(base_progress_bytes + file_transferred),
            Some(0),
            Some(TransferTaskState::Verifying),
            None,
            None,
            None,
            None,
            true,
        )
        .await;

        match upload_fut.await {
            Ok(Ok(())) => {
                let digest = format!("{:x}", hasher.finalize());
                Ok((file_transferred, Some(digest)))
            }
            Ok(Err(e)) => Err(e),
            Err(join_err) => Err(format!("上传协程异常退出: {join_err}")),
        }
    }

    /// 核心方法 B：大文件 HTTP Range + 分片级跨连接断点续传（暂停断开后再恢复可直接从已完成分片偏移继续！）
    #[allow(clippy::too_many_arguments)]
    async fn transfer_file_resumable_chunks(
        &self,
        task_id: &str,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        effective_proxy: Option<&str>,
        src_path: &str,
        src_sign: &str,
        file_size: u64,
        dst_full_path: &str,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<SingleFileTransferResult, String> {
        let encoded_dst = format!("/{}", encode_cloud_path_for_url(dst_full_path));

        // 1. 读取已有检查点或初始化新的分片会话
        let (mut upload_id, mut chunk_size, mut start_chunk_idx, mut done_bytes) = {
            let reg = self.registry.lock().await;
            if let Some(e) = reg.get(task_id) {
                (
                    e.checkpoint.upload_id.clone(),
                    e.checkpoint.chunk_size,
                    e.checkpoint.next_chunk_index,
                    e.checkpoint.completed_bytes,
                )
            } else {
                (None, 0, 0, 0)
            }
        };

        if upload_id.is_none() {
            let init_resp = client
                .post(format!("{base_url}/api/fs/multipart/init"))
                .header("Authorization", token)
                .header("File-Path", &encoded_dst)
                .header("X-File-Size", file_size.to_string())
                .send()
                .await;

            match init_resp {
                Ok(r) if r.status().is_success() => {
                    let body: Value = r.json().await.unwrap_or_else(|_| json!({}));
                    if body.get("code").and_then(|v| v.as_i64()) == Some(200) {
                        let uid = body
                            .pointer("/data/upload_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let csize = body
                            .pointer("/data/chunk_size")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(10 * 1024 * 1024);
                        if !uid.is_empty() {
                            upload_id = Some(uid.clone());
                            chunk_size = csize;
                            start_chunk_idx = 0;
                            done_bytes = 0;
                            let mut reg = self.registry.lock().await;
                            if let Some(e) = reg.get_mut(task_id) {
                                e.checkpoint.upload_id = Some(uid);
                                e.checkpoint.chunk_size = csize;
                                e.checkpoint.next_chunk_index = 0;
                                e.checkpoint.completed_bytes = 0;
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // 若目标驱动不支持 multipart，则平滑回退到纯内存环形缓冲直传
        let Some(uid) = upload_id else {
            return self
                .transfer_file_via_memory_ring(
                    task_id,
                    client,
                    base_url,
                    token,
                    effective_proxy,
                    src_path,
                    src_sign,
                    file_size,
                    dst_full_path,
                    conflict_policy,
                    base_progress_bytes,
                    ctrl_rx,
                )
                .await;
        };

        let total_chunks = file_size.div_ceil(chunk_size);
        let encoded_src = encode_cloud_path_for_url(src_path);
        let dl_url = if src_sign.is_empty() {
            format!("{base_url}/d/{encoded_src}")
        } else {
            format!(
                "{base_url}/d/{encoded_src}?sign={}",
                percent_encode_component(src_sign)
            )
        };

        for chunk_idx in start_chunk_idx..total_chunks {
            check_abort_or_pause(ctrl_rx).await?;

            let range_start = chunk_idx * chunk_size;
            let range_end = (range_start + chunk_size - 1).min(file_size - 1);
            let expected_len = range_end - range_start + 1;

            let dl_resp = client
                .get(&dl_url)
                .header("Authorization", token)
                .header("Range", format!("bytes={range_start}-{range_end}"))
                .send()
                .await
                .map_err(|e| format!("Range 拉取分片 #{chunk_idx} 失败: {e}"))?;

            if !dl_resp.status().is_success() && dl_resp.status().as_u16() != 206 {
                // 若第 0 分片即遭拒绝（例如超大云文档/快捷方式不支持 Range），回收空会话并回退通用转换流通道
                if chunk_idx == 0 && done_bytes == 0 {
                    let _ = client
                        .post(format!("{base_url}/api/fs/multipart/abort"))
                        .header("Authorization", token)
                        .header("X-Upload-Id", &uid)
                        .send()
                        .await;
                    {
                        let mut reg = self.registry.lock().await;
                        if let Some(e) = reg.get_mut(task_id) {
                            e.checkpoint.upload_id = None;
                        }
                    }
                    return self
                        .transfer_file_via_memory_ring(
                            task_id,
                            client,
                            base_url,
                            token,
                            effective_proxy,
                            src_path,
                            src_sign,
                            file_size,
                            dst_full_path,
                            conflict_policy,
                            base_progress_bytes,
                            ctrl_rx,
                        )
                        .await;
                }
                return Err(format!("源端不支持分片读取: HTTP {}", dl_resp.status()));
            }

            // 通过 4MB 内存环形缓冲边收边传当前分片
            let ring = MemoryRingBuffer::new(RING_BUFFER_MAX_BYTES);
            let reader_ring = ring.clone();
            let err_ring = ring.clone();
            let up_client = client.clone();
            let up_token = token.to_string();
            let up_url = format!("{base_url}/api/fs/multipart/chunk");
            let uid_clone = uid.clone();

            let chunk_upload_fut = tokio::spawn(async move {
                let stream_body = reqwest::Body::wrap_stream(reader_ring.into_reader_stream());
                let resp = match up_client
                    .put(&up_url)
                    .header("Authorization", up_token)
                    .header("X-Upload-Id", uid_clone)
                    .header("X-Chunk-Index", chunk_idx.to_string())
                    .header("Content-Length", expected_len)
                    .header("Content-Type", "application/octet-stream")
                    .body(stream_body)
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = format!("上传分片 #{chunk_idx} 失败: {e}");
                        err_ring.abort_sync(msg.clone());
                        return Err(msg);
                    }
                };

                let body: Value = match resp.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = format!("解析分片 #{chunk_idx} 响应失败: {e}");
                        err_ring.abort_sync(msg.clone());
                        return Err(msg);
                    }
                };
                if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
                    let msg = format!("分片 #{chunk_idx} 写入拒绝: {body}");
                    err_ring.abort_sync(msg.clone());
                    return Err(msg);
                }
                Ok(())
            });

            let mut stream = dl_resp.bytes_stream();
            let mut in_chunk_bytes = 0u64;
            let mut window_bytes = 0u64;
            let mut last_tick = Instant::now();

            while let Some(item) = stream.next().await {
                if *ctrl_rx.borrow() == ControlSignal::Paused {
                    ring.abort("__PAUSED__".to_string()).await;
                    chunk_upload_fut.abort();
                    return Err("__PAUSED__".to_string());
                }
                if *ctrl_rx.borrow() == ControlSignal::Cancelled {
                    ring.abort("__CANCELLED__".to_string()).await;
                    chunk_upload_fut.abort();
                    let _ = client
                        .post(format!("{base_url}/api/fs/multipart/abort"))
                        .header("Authorization", token)
                        .header("X-Upload-Id", &uid)
                        .send()
                        .await;
                    return Err("__CANCELLED__".to_string());
                }

                let bytes = item.map_err(|e| format!("分片 #{chunk_idx} 下载中断: {e}"))?;
                let n = bytes.len() as u64;
                ring.push(bytes).await?;
                in_chunk_bytes += n;
                window_bytes += n;

                let elapsed = last_tick.elapsed();
                if elapsed >= Duration::from_millis(120) {
                    let bps = ((window_bytes as f64) / elapsed.as_secs_f64()) as u64;
                    {
                        let mut reg = self.registry.lock().await;
                        if let Some(e) = reg.get_mut(task_id) {
                            e.item.transferred_bytes =
                                base_progress_bytes + done_bytes + in_chunk_bytes;
                            e.item.speed_bps = bps;
                        }
                    }
                    self.emit_progress_throttled().await;
                    window_bytes = 0;
                    last_tick = Instant::now();
                }
            }

            ring.finish().await;
            chunk_upload_fut
                .await
                .map_err(|e| format!("分片协程异常: {e}"))??;

            done_bytes += in_chunk_bytes;
            {
                let mut reg = self.registry.lock().await;
                if let Some(e) = reg.get_mut(task_id) {
                    e.checkpoint.next_chunk_index = chunk_idx + 1;
                    e.checkpoint.completed_bytes = done_bytes;
                    e.item.transferred_bytes = base_progress_bytes + done_bytes;
                }
            }
            self.emit_snapshot().await;
        }

        // 完成分片合并提交
        let comp_resp = client
            .post(format!("{base_url}/api/fs/multipart/complete"))
            .header("Authorization", token)
            .header("X-Upload-Id", &uid)
            .send()
            .await
            .map_err(|e| format!("完成分片合并请求失败: {e}"))?;
        let comp_body: Value = comp_resp
            .json()
            .await
            .map_err(|e| format!("解析合并响应失败: {e}"))?;
        if comp_body.get("code").and_then(|v| v.as_i64()) != Some(200) {
            return Err(format!("分片合并未通过: {comp_body}"));
        }

        Ok(SingleFileTransferResult::Transferred {
            actual_dst_full_path: dst_full_path.to_string(),
            expected_verify_bytes: file_size,
            uploaded_bytes: done_bytes,
            sha256_hex: None,
        })
    }

    // ========================================================================
    // 面向外部分享转存 & 视频流式入盘的公有受控管道与远端大小强校验原语
    // ========================================================================

    pub fn ol_manager_arc(&self) -> Arc<Mutex<OpenListManager>> {
        self.ol_manager.clone()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_external_progress(
        &self,
        task_id: &str,
        total_bytes: Option<u64>,
        transferred_bytes: Option<u64>,
        speed_bps: Option<u64>,
        state: Option<TransferTaskState>,
        sub_done: Option<usize>,
        sub_total: Option<usize>,
        dst_full_path: Option<String>,
        verified: Option<bool>,
        force_emit: bool,
    ) {
        {
            let mut reg = self.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                // 若任务已被暂停或取消，严禁后台延迟回调把状态偷刷回流式传输
                if matches!(
                    e.item.state,
                    TransferTaskState::Paused | TransferTaskState::Cancelled
                ) || *e.ctrl_rx.borrow() != ControlSignal::Running
                {
                    return;
                }
                if let Some(tb) = total_bytes {
                    e.item.total_bytes = tb;
                }
                if let Some(xb) = transferred_bytes {
                    e.item.transferred_bytes = xb;
                }
                if let Some(sp) = speed_bps {
                    e.item.speed_bps = sp;
                }
                if let Some(st) = state {
                    e.item.state = st;
                }
                if let Some(sd) = sub_done {
                    e.item.sub_files_done = sd;
                }
                if let Some(stotal) = sub_total {
                    e.item.sub_files_total = stotal;
                }
                if let Some(dp) = dst_full_path {
                    e.item.dst_full_path = dp;
                }
                if let Some(vf) = verified {
                    e.item.verified = vf;
                }
            }
        }
        if force_emit {
            self.emit_snapshot().await;
        } else {
            self.emit_progress_throttled().await;
        }
    }

    pub async fn check_external_ctrl(
        &self,
        task_id: &str,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<(), String> {
        wait_if_paused_or_cancelled(ctrl_rx, self, task_id).await
    }

    pub async fn set_video_ingest_stage(&self, task_id: &str, stage: VideoIngestStage) {
        {
            let mut registry = self.registry.lock().await;
            let Some(entry) = registry.get_mut(task_id) else { return };
            if *entry.ctrl_rx.borrow() != ControlSignal::Running
                || entry.item.video_ingest_stage == Some(stage)
            {
                return;
            }
            entry.item.video_ingest_stage = Some(stage);
        }
        self.emit_snapshot().await;
    }

    pub(crate) async fn verified_video_ingest(&self, task_id: &str) -> Option<(String, u64)> {
        let registry = self.registry.lock().await;
        let task = &registry.get(task_id)?.item;
        task.verified.then(|| (task.dst_full_path.clone(), task.total_bytes))
    }

    pub(crate) async fn mark_video_ingest_verified(&self, task_id: &str, path: &str, size: u64) {
        self.update_external_progress(
            task_id, Some(size), Some(size), Some(0), Some(TransferTaskState::Verifying),
            Some(1), Some(1), Some(path.to_owned()), Some(true), true,
        ).await;
    }

    pub(crate) async fn set_video_subtitle_notice(&self, task_id: &str, notice: String) {
        let mut registry = self.registry.lock().await;
        if let Some(entry) = registry.get_mut(task_id).filter(|entry| *entry.ctrl_rx.borrow() == ControlSignal::Running) {
            entry.item.video_subtitle_notice = Some(notice);
        }
    }

/// 判断目标路径是否命中需要唤醒的 Google Drive（同时支持传统 `/gdrive*` 路径和任意自定义重命名挂载点如 `/166`）
fn should_wake_standby_for_path(clean_dst: &str, standby_mounts: &[String]) -> bool {
    if standby_mounts.is_empty() {
        return false;
    }
    if crate::storage::CloudDriveKind::from_driver_or_path("", clean_dst)
        == crate::storage::CloudDriveKind::Gdrive
    {
        return true;
    }
    let clean_lower = clean_dst.trim_end_matches('/').to_ascii_lowercase();
    standby_mounts.iter().any(|mount| {
        let m = mount.trim().trim_end_matches('/').to_ascii_lowercase();
        !m.is_empty() && (clean_lower == m || clean_lower.starts_with(&format!("{m}/")))
    })
}

    pub async fn ensure_remote_dir_recursive(&self, dir_path: &str) -> Result<(), String> {
        let (client, base_url, token, _) = self.get_http_ctx().await?;
        let clean = normalize_cloud_path(dir_path);

        // 自愈保障：若目标目录位于任意待机 Google Drive 挂载点（含自定义重命名路径如 /166），写入前自动即时唤醒挂载
        let data_dir = {
            let mgr = self.ol_manager.lock().await;
            mgr.paths.data_dir.clone()
        };
        let standby_mounts = crate::vpn_guard::read_standby_mounts(&data_dir);
        if Self::should_wake_standby_for_path(&clean, &standby_mounts) {
            let woke = crate::vpn_guard::reconcile_runtime_gdrive_state(
                &client,
                &base_url,
                &token,
                &data_dir,
                true,
            )
            .await;
            if woke {
                let mut mgr = self.ol_manager.lock().await;
                let _ = mgr.refresh_storage_summary().await;
                if let Some(ref app) = self.app_handle {
                    let _ = app.emit("drives-updated", ());
                }
            }
        }

        let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() <= 1 {
            return Ok(());
        }
        let mut acc = format!("/{}", segs[0]);
        for seg in &segs[1..] {
            let parent = acc.clone();
            acc = format!("{acc}/{seg}");
            if let Ok(listing) = list_directory(&client, &base_url, &token, &parent, false).await {
                if listing.items.iter().any(|i| i.is_dir && i.name == *seg) {
                    continue;
                }
            }
            let _ = make_directory(&client, &base_url, &token, &acc).await;
        }
        Ok(())
    }

    /// 内存字节块（如导出后的 Google Docs、字幕 `.vtt`、章节 `.chapters.json`）安全清洗命名上传 + 远端大小强校验
    pub async fn upload_prepared_bytes_verified(
        &self,
        task_id: &str,
        dst_dir: &str,
        raw_file_name: &str,
        payload: Bytes,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
    ) -> Result<Option<(String, u64)>, String> {
        let (client, base_url, token, _) = self.get_http_ctx().await?;
        self.ensure_remote_dir_recursive(dst_dir).await?;

        let safe_name = sanitize_cross_cloud_name(raw_file_name);
        let Some(final_dst_path) = self
            .resolve_target_conflict(
                &client,
                &base_url,
                &token,
                dst_dir,
                &safe_name,
                conflict_policy,
            )
            .await?
        else {
            return Ok(None);
        };

        let exact_size = payload.len() as u64;
        Self::put_prepared_bytes(&client, &base_url, &token, &final_dst_path, &safe_name, payload).await?;

        let dst_parent = parent_cloud_dir(&final_dst_path);
        let _ = list_directory(&client, &base_url, &token, &dst_parent, true).await;
        let (remote_size, _) = self
            .query_remote_file_meta(&client, &base_url, &token, &final_dst_path)
            .await?;
        if remote_size != exact_size {
            return Err(format!(
                "远端文件大小强校验不一致 ({safe_name})：远端 {remote_size} B != 预期 {exact_size} B"
            ));
        }

        self.update_external_progress(
            task_id,
            None,
            Some(base_progress_bytes + exact_size),
            None,
            None,
            None,
            None,
            Some(final_dst_path.clone()),
            None,
            false,
        )
        .await;

        Ok(Some((final_dst_path, exact_size)))
    }

    async fn put_prepared_bytes(
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        final_dst_path: &str,
        safe_name: &str,
        payload: Bytes,
    ) -> Result<(), String> {
        let exact_size = payload.len() as u64;
        let encoded_dst = format!("/{}", encode_cloud_path_for_url(final_dst_path));
        let resp = client
            .put(format!("{base_url}/api/fs/put"))
            .header("Authorization", token)
            .header("File-Path", encoded_dst)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", exact_size)
            .header("As-Task", "false")
            .body(payload)
            .send()
            .await
            .map_err(|e| format!("写入目标网盘失败 ({safe_name}): {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("网盘写入 {safe_name} 返回 HTTP {}", resp.status().as_u16()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析上传响应失败 ({safe_name}): {e}"))?;
        if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
            return Err(format!(
                "上传 {safe_name} 被拒绝: {}",
                body.get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误")
            ));
        }

        Ok(())
    }

    pub(crate) async fn upload_video_subtitle_verified(
        &self,
        dir: &str,
        name: &str,
        payload: Bytes,
        policy: ConflictPolicy,
    ) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let (client, base_url, token, _) = self.get_http_ctx().await?;
            let name = sanitize_cross_cloud_name(name);
            let mut destination = self.resolve_target_conflict(&client, &base_url, &token, dir, &name, policy).await;
            if destination.is_err() {
                let mkdir_error = make_directory(&client, &base_url, &token, dir).await.err();
                let parent = parent_cloud_dir(dir);
                for delay_ms in [0, 350, 900, 1_800] {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    destination = self.resolve_target_conflict(&client, &base_url, &token, dir, &name, policy).await;
                    if destination.is_ok() {
                        break;
                    }
                    // 一些网盘在创建目录后仍通过父目录的缓存解析子目录。
                    let _ = list_directory(&client, &base_url, &token, &parent, true).await;
                }
                destination = destination.map_err(|error| {
                    format!("字幕目录暂不可用（{}）", mkdir_error.unwrap_or(error))
                });
            }
            let Some(path) = destination? else { return Ok(()) };
            let size = payload.len() as u64;
            Self::put_prepared_bytes(&client, &base_url, &token, &path, &name, payload).await?;
            self.verify_video_ingest_file(&client, &base_url, &token, &path, size).await
        }).await.map_err(|_| "网盘未在 30 秒内确认字幕写入".to_owned())?
    }

    async fn verify_video_ingest_file(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        path: &str,
        size: u64,
    ) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut last_error = String::new();
            for delay_ms in [0, 350, 900, 1_800] {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    let parent = parent_cloud_dir(path);
                    let _ = tokio::time::timeout(Duration::from_secs(3), list_directory(client, base_url, token, &parent, true)).await;
                }
                match self.query_remote_file_meta(client, base_url, token, path).await {
                    Ok((remote, _)) if remote == size => return Ok(()),
                    Ok((remote, _)) => last_error = format!("远端 {remote} B，预期 {size} B"),
                    Err(error) => last_error = error,
                }
            }
            Err(format!("网盘未确认文件完整性：{last_error}"))
        }).await.map_err(|_| "校验网盘文件大小超时".to_owned())?
    }

    /// 外部 HTTP 响应字节流经 4MB 内存环形缓冲零落盘直传目标网盘 + 远端大小强校验
    #[allow(clippy::too_many_arguments)]
    pub async fn stream_http_response_to_cloud_verified(
        &self,
        task_id: &str,
        dl_resp: reqwest::Response,
        known_size: Option<u64>,
        dst_dir: &str,
        raw_file_name: &str,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<Option<(String, u64)>, String> {
        let exact_opt = known_size
            .filter(|&n| n > 0)
            .or_else(|| dl_resp.content_length().filter(|&n| n > 0));

        // 若上游未提供 Content-Length 且体积较小（如动态小文件），退回有界内存收集后上传
        let Some(exact_size) = exact_opt else {
            let full_bytes = dl_resp
                .bytes()
                .await
                .map_err(|e| format!("读取无长度流失败: {e}"))?;
            return self
                .upload_prepared_bytes_verified(
                    task_id,
                    dst_dir,
                    raw_file_name,
                    full_bytes,
                    conflict_policy,
                    base_progress_bytes,
                )
                .await;
        };

        let (client, base_url, token, _) = self.get_http_ctx().await?;
        self.ensure_remote_dir_recursive(dst_dir).await?;

        let safe_name = sanitize_cross_cloud_name(raw_file_name);
        let Some(final_dst_path) = self
            .resolve_target_conflict(
                &client,
                &base_url,
                &token,
                dst_dir,
                &safe_name,
                conflict_policy,
            )
            .await?
        else {
            return Ok(None);
        };

        let (uploaded, _sha) = self
            .pipe_response_via_memory_ring(
                task_id,
                &client,
                &base_url,
                &token,
                dl_resp,
                exact_size,
                &final_dst_path,
                base_progress_bytes,
                ctrl_rx,
            )
            .await?;

        if uploaded != exact_size {
            return Err(format!(
                "流传输字节不完整 ({safe_name})：已传 {uploaded} B != 预期 {exact_size} B"
            ));
        }

        let dst_parent = parent_cloud_dir(&final_dst_path);
        let _ = list_directory(&client, &base_url, &token, &dst_parent, true).await;
        let (remote_size, _) = self
            .query_remote_file_meta(&client, &base_url, &token, &final_dst_path)
            .await?;
        if remote_size != exact_size {
            return Err(format!(
                "远端文件大小强校验未通过 ({safe_name})：远端 {remote_size} B != 预期 {exact_size} B"
            ));
        }

        Ok(Some((final_dst_path, exact_size)))
    }

    /// 将 `Release\data\temp` 下的临时媒体文件高速流式分块上传至目标网盘 + 远端大小强校验（零全量读入内存）
    /// - 目标为 `/gdrive` 时：优先走 Rust 原生 HTTP/1.1 16MB 直传 + 会话级原地续传通道（破除 Go H2 16KB 窗口 19.6KB/s 锁死）；
    /// - 目标为 `/quark` / `/aliyun` 时：走 16MB 大缓冲国内直连流通道。
    #[allow(clippy::too_many_arguments)]
    pub async fn stream_local_file_to_cloud_verified(
        &self,
        task_id: &str,
        local_path: &std::path::Path,
        dst_dir: &str,
        raw_file_name: &str,
        conflict_policy: ConflictPolicy,
        base_progress_bytes: u64,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<Option<(String, u64)>, String> {
        let meta = tokio::fs::metadata(local_path)
            .await
            .map_err(|e| format!("读取本地文件信息失败: {e}"))?;
        let exact_size = meta.len();

        let (client, base_url, token, effective_proxy) = self.get_http_ctx().await?;
        let clean_dst = normalize_cloud_path(dst_dir);
        let video_ingest = self.registry.lock().await.get(task_id)
            .is_some_and(|entry| entry.item.video_ingest_stage == Some(VideoIngestStage::Uploading));

        // 0 字节空文件快速通道（兼容所有网盘且无需开启分块会话）
        if exact_size == 0 {
            check_abort_or_pause(ctrl_rx).await?;
            return self
                .upload_prepared_bytes_verified(
                    task_id,
                    &clean_dst,
                    raw_file_name,
                    Bytes::new(),
                    conflict_policy,
                    base_progress_bytes,
                )
                .await;
        }

        // 若目标位于任意待机 Google Drive 挂载点（含重命名后的自定义挂载路径如 /166），先即时唤醒存储配置
        let data_dir = {
            let mgr = self.ol_manager.lock().await;
            mgr.paths.data_dir.clone()
        };
        let standby_mounts = crate::vpn_guard::read_standby_mounts(&data_dir);
        if Self::should_wake_standby_for_path(&clean_dst, &standby_mounts) {
            let woke = crate::vpn_guard::reconcile_runtime_gdrive_state(
                &client,
                &base_url,
                &token,
                &data_dir,
                true,
            )
            .await;
            if woke {
                let mut mgr = self.ol_manager.lock().await;
                let _ = mgr.refresh_storage_summary().await;
                if let Some(ref app) = self.app_handle {
                    let _ = app.emit("drives-updated", ());
                }
            }
        }

        // 不按路径名 `/gdrive` 硬猜测：由 `gdrive_direct` 按 OpenList 真实 driver == "GoogleDrive" 精准识别，
        // 即使挂载路径已改名为 `/166` / `/work` 也 100% 直通 Rust 原生 HTTP/1.1 64MB 高速直传通道；非 GoogleDrive 直接返回 Ok(None)。
        if !clean_dst.starts_with("/local") && clean_dst != "/local" {
            if let Some(direct_res) = crate::gdrive_direct::try_upload_local_file_to_gdrive_direct(
                self,
                task_id,
                &client,
                &base_url,
                &token,
                effective_proxy.as_deref(),
                local_path,
                &clean_dst,
                raw_file_name,
                conflict_policy,
                base_progress_bytes,
                ctrl_rx,
            )
            .await?
            {
                return Ok(direct_res);
            }
        }

        self.ensure_remote_dir_recursive(&clean_dst).await?;

        let safe_name = sanitize_cross_cloud_name(raw_file_name);
        let Some(final_dst_path) = self
            .resolve_target_conflict(
                &client,
                &base_url,
                &token,
                &clean_dst,
                &safe_name,
                conflict_policy,
            )
            .await?
        else {
            return Ok(None);
        };

        let encoded_dst = format!("/{}", encode_cloud_path_for_url(&final_dst_path));
        let put_url = format!("{base_url}/api/fs/put");

        let ring = MemoryRingBuffer::new(RING_BUFFER_MAX_BYTES);
        let reader_ring = ring.clone();
        let err_ring = ring.clone();
        let up_client = client.clone();
        let up_token = token.clone();

        let (sent_tx, mut sent_rx) = watch::channel(0_u64);
        let mut upload_fut = tokio::task::JoinSet::new();
        upload_fut.spawn(async move {
            let body_stream = reqwest::Body::wrap_stream(reader_ring.into_reader_stream().inspect(move |chunk| {
                if video_ingest {
                    if let Ok(bytes) = chunk {
                        sent_tx.send_modify(|sent| *sent += bytes.len() as u64);
                    }
                }
            }));
            let resp = match up_client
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
                    let msg = format!("流式上传本地临时文件失败: {e}");
                    err_ring.abort_sync(msg.clone());
                    return Err(msg);
                }
            };

            let json_body: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("解析上传响应失败: {e}");
                    err_ring.abort_sync(msg.clone());
                    return Err(msg);
                }
            };
            if json_body.get("code").and_then(|v| v.as_i64()) != Some(200) {
                let msg = format!(
                    "目标网盘拒绝写入: {}",
                    json_body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未知错误")
                );
                err_ring.abort_sync(msg.clone());
                return Err(msg);
            }
            Ok(())
        });

        let mut file = tokio::fs::File::open(local_path)
            .await
            .map_err(|e| format!("打开本地临时文件失败: {e}"))?;
        let mut uploaded = 0u64;
        let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();
        let mut last_tick = Instant::now();

        loop {
            if let Err(ctrl_err) = wait_if_paused_or_cancelled(ctrl_rx, self, task_id).await {
                ring.abort(ctrl_err.clone()).await;
                upload_fut.abort_all();
                return Err(ctrl_err);
            }
            use tokio::io::AsyncReadExt;
            let mut chunk_buf = bytes::BytesMut::with_capacity(2 * 1024 * 1024);
            let n = file
                .read_buf(&mut chunk_buf)
                .await
                .map_err(|e| format!("读取本地临时块异常: {e}"))?;
            if n == 0 {
                break;
            }
            if let Err(push_err) = ring.push(chunk_buf.freeze()).await {
                let final_err = if let Ok(Some(Ok(Err(up_err)))) =
                    tokio::time::timeout(Duration::from_millis(200), upload_fut.join_next()).await
                {
                    up_err
                } else {
                    push_err
                };
                return Err(final_err);
            }
            uploaded += n as u64;
            let bps = speed_meter.record_and_compute(n as u64);

            if last_tick.elapsed() >= Duration::from_millis(120) {
                let progress_bytes = if video_ingest { *sent_rx.borrow() } else { uploaded };
                self.update_external_progress(
                    task_id,
                    None,
                    Some(base_progress_bytes + progress_bytes),
                    Some(bps),
                    None,
                    None,
                    None,
                    None,
                    None,
                    false,
                )
                .await;
                last_tick = Instant::now();
            }
        }

        ring.finish().await;
        let mut early_ack = None;
        if video_ingest {
            while *sent_rx.borrow_and_update() < exact_size {
                tokio::select! {
                    ack = upload_fut.join_next() => {
                        early_ack = Some(ack);
                        break;
                    }
                    change = tokio::time::timeout(Duration::from_secs(120), sent_rx.changed()) => {
                        match change {
                            Ok(Ok(())) => {
                                let sent = *sent_rx.borrow();
                                self.update_external_progress(
                                    task_id, None, Some(base_progress_bytes + sent), None,
                                    None, None, None, None, None, false,
                                ).await;
                            }
                            Ok(Err(_)) => break,
                            Err(_) => return Err("视频上传连续 120 秒无进展，请检查网盘连接".into()),
                        }
                    }
                }
            }
        }
        self.update_external_progress(
            task_id,
            None,
            Some(base_progress_bytes + uploaded),
            Some(0),
            Some(TransferTaskState::Verifying),
            None,
            None,
            None,
            None,
            true,
        )
        .await;

        let acknowledged = if let Some(ack) = early_ack {
            ack
        } else if video_ingest {
            tokio::time::timeout(Duration::from_secs(120), upload_fut.join_next()).await
                .map_err(|_| "网盘未在 120 秒内确认视频写入，请检查目标目录后重试")?
        } else {
            upload_fut.join_next().await
        };
        match acknowledged {
            Some(Ok(Ok(()))) => {}
            Some(Ok(Err(e))) => return Err(e),
            Some(Err(join_err)) => return Err(format!("上传协程异常终止: {join_err}")),
            None => return Err("上传协程未返回写入结果".into()),
        }

        if uploaded != exact_size {
            return Err(format!(
                "上传字节数不完整 ({safe_name})：{uploaded} B != {exact_size} B"
            ));
        }

        if video_ingest {
            self.verify_video_ingest_file(&client, &base_url, &token, &final_dst_path, exact_size).await?;
        } else {
            let dst_parent = parent_cloud_dir(&final_dst_path);
            let _ = list_directory(&client, &base_url, &token, &dst_parent, true).await;
            let (remote_size, _) = self
                .query_remote_file_meta(&client, &base_url, &token, &final_dst_path)
                .await?;
            if remote_size != exact_size {
                return Err(format!(
                    "远端字节大小强校验失败 ({safe_name})：远端 {remote_size} B != 本地 {exact_size} B"
                ));
            }
        }

        Ok(Some((final_dst_path, exact_size)))
    }
}

async fn check_abort_or_pause(ctrl_rx: &mut watch::Receiver<ControlSignal>) -> Result<(), String> {
    match *ctrl_rx.borrow() {
        ControlSignal::Running => Ok(()),
        ControlSignal::Paused => Err("__PAUSED__".to_string()),
        ControlSignal::Cancelled => Err("__CANCELLED__".to_string()),
    }
}

/// 抢占式控制信号检查：一旦检测到 Paused 或 Cancelled，绝不原地阻塞占槽位，立即返回对应错误以释放并发位拉起下一任务！
async fn wait_if_paused_or_cancelled(
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
    _engine: &TransferEngine,
    _task_id: &str,
) -> Result<(), String> {
    check_abort_or_pause(ctrl_rx).await
}

fn parent_cloud_dir(full_path: &str) -> String {
    let clean = normalize_cloud_path(full_path);
    match clean.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => clean[..idx].to_string(),
    }
}

fn file_name_of_cloud_path(full_path: &str) -> String {
    let clean = normalize_cloud_path(full_path);
    clean
        .rsplit_once('/')
        .map(|(_, name)| name.to_string())
        .unwrap_or(clean)
}

fn hex_sha256_empty() -> String {
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string()
}

fn is_ignored_local_system_junk(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "desktop.ini" | "thumbs.db" | ".ds_store"
    )
}

#[cfg(windows)]
fn try_resolve_windows_lnk_shortcut(path: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("lnk") {
        return None;
    }

    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; (New-Object -ComObject WScript.Shell).CreateShortcut($env:CG_LNK_PATH).TargetPath",
        ])
        .env("CG_LNK_PATH", path.as_os_str())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    let target_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if target_str.is_empty() {
        return None;
    }
    let candidate = std::path::PathBuf::from(target_str);
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// 解析待上传的本地路径：自动解引用桌面 `.lnk` 快捷方式、拦截整盘根目录/自身运行目录误传、返回 `(真实路径, 展示名, 是否目录, 初始字节大小)`
async fn resolve_local_upload_entry(
    raw_path: &str,
    app_data_dir: &std::path::Path,
    allow_shortcut_resolve: bool,
) -> Result<(std::path::PathBuf, String, bool, u64), String> {
    let initial = std::path::PathBuf::from(raw_path);
    if !initial.exists() {
        return Err(format!("本地文件或文件夹不存在: {raw_path}"));
    }

    #[cfg(windows)]
    let effective = if allow_shortcut_resolve {
        let path_clone = initial.clone();
        tokio::task::spawn_blocking(move || try_resolve_windows_lnk_shortcut(&path_clone))
            .await
            .ok()
            .flatten()
            .unwrap_or(initial)
    } else {
        initial
    };

    #[cfg(not(windows))]
    let effective = {
        let _ = allow_shortcut_resolve;
        initial
    };

    let meta = tokio::fs::metadata(&effective)
        .await
        .map_err(|e| format!("读取本地路径失败 ({}): {e}", effective.display()))?;

    let Some(os_name) = effective.file_name() else {
        return Err(format!(
            "不支持直接上传整块物理磁盘根目录 ({})，请选择具体的文件夹或文件",
            effective.display()
        ));
    };
    let display_name = os_name.to_string_lossy().to_string();

    // 防自包含环路保护：禁止将软件自身的 OpenList 运行数据目录递归上传
    if meta.is_dir() {
        if let (Ok(canon_src), Ok(canon_data)) = (
            std::fs::canonicalize(&effective),
            std::fs::canonicalize(app_data_dir),
        ) {
            if canon_src == canon_data || canon_data.starts_with(&canon_src) {
                return Err(format!(
                    "无法上传：目录「{}」包含 PureCloud 运行数据，请勿整夹上传",
                    display_name
                ));
            }
        }
    }

    let is_dir = meta.is_dir();
    let size = if is_dir { 0 } else { meta.len() };
    Ok((effective, display_name, is_dir, size))
}

struct LocalPathUploadRunner {
    local_path: std::path::PathBuf,
    is_dir: bool,
    display_name: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
}

impl LocalPathUploadRunner {
    async fn run_single_file(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<TransferTaskState, String> {
        match engine
            .stream_local_file_to_cloud_verified(
                task_id,
                &self.local_path,
                &self.dst_dir,
                &self.display_name,
                self.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?
        {
            Some((final_dst_path, exact_size)) => {
                engine
                    .update_external_progress(
                        task_id,
                        Some(exact_size),
                        Some(exact_size),
                        Some(0),
                        None,
                        Some(1),
                        Some(1),
                        Some(final_dst_path),
                        Some(true),
                        true,
                    )
                    .await;
                Ok(TransferTaskState::Completed)
            }
            None => Ok(TransferTaskState::Skipped),
        }
    }

    async fn run_folder_recursive(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<TransferTaskState, String> {
        let dst_root = join_cloud_path(&self.dst_dir, &self.display_name);

        // 1. BFS 扫描本地文件夹下的所有子目录（含空目录）与子文件
        let mut rel_dirs_to_create: Vec<String> = vec![String::new()];
        // (rel_key, safe_dst_rel_dir, safe_file_name, local_file_path, file_size)
        let mut files_plan: Vec<(String, String, String, std::path::PathBuf, u64)> = Vec::new();
        let mut bfs: VecDeque<(std::path::PathBuf, String, String)> = VecDeque::new();
        bfs.push_back((self.local_path.clone(), String::new(), String::new()));

        while let Some((cur_dir_path, cur_rel_key, cur_safe_dst_rel)) = bfs.pop_front() {
            engine.check_external_ctrl(task_id, ctrl_rx).await?;
            let mut rd = tokio::fs::read_dir(&cur_dir_path)
                .await
                .map_err(|e| format!("扫描本地目录失败 ({}): {e}", cur_dir_path.display()))?;

            let mut entries = Vec::new();
            while let Some(ent) = rd
                .next_entry()
                .await
                .map_err(|e| format!("读取本地目录项失败: {e}"))?
            {
                entries.push(ent);
            }
            entries.sort_by_key(|e| e.file_name());

            for ent in entries {
                let raw_name = ent.file_name().to_string_lossy().to_string();
                if is_ignored_local_system_junk(&raw_name) {
                    continue;
                }
                let entry_path = ent.path();
                let Ok(ft) = tokio::fs::metadata(&entry_path).await else {
                    continue;
                };

                let child_rel_key = if cur_rel_key.is_empty() {
                    raw_name.clone()
                } else {
                    format!("{cur_rel_key}/{raw_name}")
                };
                let safe_name = sanitize_cross_cloud_name(&raw_name);

                if ft.is_dir() {
                    let child_dst_rel = if cur_safe_dst_rel.is_empty() {
                        safe_name
                    } else {
                        format!("{cur_safe_dst_rel}/{safe_name}")
                    };
                    rel_dirs_to_create.push(child_dst_rel.clone());
                    bfs.push_back((entry_path, child_rel_key, child_dst_rel));
                } else if ft.is_file() {
                    files_plan.push((
                        child_rel_key,
                        cur_safe_dst_rel.clone(),
                        safe_name,
                        entry_path,
                        ft.len(),
                    ));
                }
            }
        }

        let total_folder_bytes: u64 = files_plan.iter().map(|(_, _, _, _, sz)| *sz).sum();
        let total_files_count = files_plan.len();

        let (already_done_rels, mut cumulative_done_bytes) = {
            let mut reg = engine.registry.lock().await;
            if let Some(e) = reg.get_mut(task_id) {
                e.item.total_bytes = total_folder_bytes;
                e.item.sub_files_total = total_files_count.max(1);
                let done_set = e.checkpoint.completed_rel_files.clone();
                let done_bytes = e.checkpoint.completed_actual_bytes;
                e.item.transferred_bytes = done_bytes;
                e.item.sub_files_done = done_set.len();
                (done_set, done_bytes)
            } else {
                (Vec::new(), 0u64)
            }
        };
        engine.emit_snapshot().await;

        // 2. 在目标网盘递归建立目录树（兼容空文件夹保留）
        for rel_d in &rel_dirs_to_create {
            engine.check_external_ctrl(task_id, ctrl_rx).await?;
            let target_dir_path = if rel_d.is_empty() {
                dst_root.clone()
            } else {
                join_cloud_path(&dst_root, rel_d)
            };
            engine.ensure_remote_dir_recursive(&target_dir_path).await?;
        }

        if files_plan.is_empty() {
            engine
                .update_external_progress(
                    task_id,
                    Some(0),
                    Some(0),
                    Some(0),
                    None,
                    Some(1),
                    Some(1),
                    Some(dst_root),
                    Some(true),
                    true,
                )
                .await;
            return Ok(TransferTaskState::Completed);
        }

        // 3. 逐个子文件流式上传 + 远端大小强校验 + 断点记录
        for (rel_key, safe_dst_rel_dir, safe_file_name, local_file_path, _f_sz) in files_plan {
            if already_done_rels.contains(&rel_key) {
                continue;
            }
            engine.check_external_ctrl(task_id, ctrl_rx).await?;

            let target_sub_dir = if safe_dst_rel_dir.is_empty() {
                dst_root.clone()
            } else {
                join_cloud_path(&dst_root, &safe_dst_rel_dir)
            };

            if let Some((_actual_dst, verified_sz)) = engine
                .stream_local_file_to_cloud_verified(
                    task_id,
                    &local_file_path,
                    &target_sub_dir,
                    &safe_file_name,
                    self.conflict_policy,
                    cumulative_done_bytes,
                    ctrl_rx,
                )
                .await?
            {
                cumulative_done_bytes += verified_sz;
            }

            {
                let mut reg = engine.registry.lock().await;
                if let Some(e) = reg.get_mut(task_id) {
                    e.checkpoint.completed_rel_files.push(rel_key);
                    e.checkpoint.completed_actual_bytes = cumulative_done_bytes;
                    e.item.transferred_bytes = cumulative_done_bytes;
                    e.item.sub_files_done = e.checkpoint.completed_rel_files.len();
                    e.item.speed_bps = 0;
                }
            }
            engine.emit_snapshot().await;
        }

        engine
            .update_external_progress(
                task_id,
                Some(total_folder_bytes),
                Some(cumulative_done_bytes),
                Some(0),
                None,
                None,
                None,
                Some(dst_root),
                Some(true),
                true,
            )
            .await;

        Ok(TransferTaskState::Completed)
    }
}

impl ExternalJobRunner for LocalPathUploadRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>>
    {
        Box::pin(async move {
            if self.is_dir {
                self.run_folder_recursive(engine, task_id, &mut ctrl_rx)
                    .await
            } else {
                self.run_single_file(engine, task_id, &mut ctrl_rx).await
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_memory_ring_buffer_backpressure_and_integrity() {
        // 设定仅 1024 字节上限的环形缓冲，推入 16 KB 数据验证背压不丢字节且顺序严格一致
        let ring = MemoryRingBuffer::new(1024);
        let producer = ring.clone();

        let expected: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
        let expected_clone = expected.clone();

        let write_handle = tokio::spawn(async move {
            for chunk in expected_clone.chunks(300) {
                producer
                    .push(Bytes::copy_from_slice(chunk))
                    .await
                    .expect("push ok");
            }
            producer.finish().await;
        });

        let mut received = Vec::new();
        let mut stream = Box::pin(ring.into_reader_stream());
        while let Some(res) = stream.next().await {
            let chunk = res.expect("read ok");
            received.extend_from_slice(&chunk);
        }

        write_handle.await.unwrap();
        assert_eq!(received.len(), expected.len());
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn test_memory_ring_buffer_no_deadlock_when_reader_drops_early() {
        // 模拟目标网盘拒绝写入导致消费者流在生产者阻塞等待空间时中途 Drop：
        // 正在挂起等待空间的生产者必须被 RingReaderStream::drop 毫秒级唤醒并返回错误，绝不死锁
        let ring = MemoryRingBuffer::new(1024);
        let producer = ring.clone();

        let reader_handle = tokio::spawn(async move {
            let mut stream = Box::pin(ring.into_reader_stream());
            // 先读取第 1 块，随后短暂等待生产者填满缓冲区进入 Pending 状态后模拟连接断开 Drop
            let first = stream.next().await;
            assert!(first.is_some());
            tokio::time::sleep(Duration::from_millis(25)).await;
            drop(stream);
        });

        let push_result = tokio::time::timeout(Duration::from_millis(500), async move {
            for _ in 0..32 {
                producer.push(Bytes::from(vec![7u8; 512])).await?;
            }
            Ok::<(), String>(())
        })
        .await
        .expect("生产者不应死锁超时");

        reader_handle.await.unwrap();
        assert!(push_result.is_err(), "消费者提前断开后生产者应立即收到错误");
    }

    struct PreemptTestRunner {
        hold_open: Arc<AtomicUsize>,
        started_notify: Arc<tokio::sync::Notify>,
    }

    impl ExternalJobRunner for PreemptTestRunner {
        fn run<'a>(
            &'a self,
            engine: &'a Arc<TransferEngine>,
            task_id: &'a str,
            mut ctrl_rx: watch::Receiver<ControlSignal>,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>>
        {
            Box::pin(async move {
                self.started_notify.notify_one();
                while self.hold_open.load(Ordering::SeqCst) == 1 {
                    engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                    tokio::select! {
                        _ = ctrl_rx.changed() => {
                            engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(15)) => {}
                    }
                }
                Ok(TransferTaskState::Completed)
            })
        }
    }

    fn isolated_test_paths(tag: &str) -> crate::paths::AppPaths {
        let root = std::env::temp_dir().join(format!(
            "cg_transfer_test_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let data_dir = root.join("data");
        let bin_dir = data_dir.join("bin");
        let temp_dir = data_dir.join("temp");
        let webview_dir = data_dir.join("webview2");
        let _ = std::fs::create_dir_all(&temp_dir);
        crate::paths::AppPaths {
            data_dir: data_dir.clone(),
            bin_dir,
            temp_dir,
            webview_dir,
            config_file: data_dir.join("cloudglass_config.json"),
            bridge_config_file: data_dir.join("companion_bridge.json"),
            video_cookies_file: data_dir.join("video_cookies.txt"),
            release_dir: root,
        }
    }

    #[tokio::test]
    async fn test_pause_immediately_frees_slot_and_starts_next_queued_task() {
        let paths = isolated_test_paths("pause_slot");
        let test_root = paths.release_dir.clone();
        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths, cfg, px)));
        let engine = Arc::new(TransferEngine::new(mgr, 1));

        let hold1 = Arc::new(AtomicUsize::new(1));
        let start1 = Arc::new(tokio::sync::Notify::new());
        let (t1_id, _) = engine
            .enqueue_external_job(
                "slow_video_1.mp4".to_string(),
                "https://example.com/1".to_string(),
                "/gdrive/test".to_string(),
                CloudDriveKind::Other,
                100_000,
                false,
                1,
                ConflictPolicy::Rename,
                Arc::new(PreemptTestRunner {
                    hold_open: hold1.clone(),
                    started_notify: start1.clone(),
                }),
            )
            .await
            .expect("enqueue t1");
        start1.notified().await;

        let hold2 = Arc::new(AtomicUsize::new(0));
        let start2 = Arc::new(tokio::sync::Notify::new());
        let (t2_id, snap_before) = engine
            .enqueue_external_job(
                "fast_video_2.mp4".to_string(),
                "https://example.com/2".to_string(),
                "/gdrive/test".to_string(),
                CloudDriveKind::Other,
                50_000,
                false,
                1,
                ConflictPolicy::Rename,
                Arc::new(PreemptTestRunner {
                    hold_open: hold2,
                    started_notify: start2.clone(),
                }),
            )
            .await
            .expect("enqueue t2");

        let st1_before = snap_before.tasks.iter().find(|t| t.id == t1_id).unwrap().state;
        let st2_before = snap_before.tasks.iter().find(|t| t.id == t2_id).unwrap().state;
        assert_eq!(st1_before, TransferTaskState::Transferring);
        assert_eq!(st2_before, TransferTaskState::Queued);

        // 点击暂停 t1：必须 0ms 释放唯一槽位，并当场自动调度拉起排队中的 t2
        let snap_paused = engine.pause_task(&t1_id).await.expect("pause t1");
        let st1_paused = snap_paused.tasks.iter().find(|t| t.id == t1_id).unwrap().state;
        let st2_dispatched = snap_paused.tasks.iter().find(|t| t.id == t2_id).unwrap().state;
        assert_eq!(st1_paused, TransferTaskState::Paused);
        assert!(
            matches!(
                st2_dispatched,
                TransferTaskState::Transferring | TransferTaskState::Completed
            ),
            "暂停任务 1 后任务 2 必须立即抢占启动，实际状态: {st2_dispatched:?}"
        );

        tokio::time::timeout(Duration::from_millis(500), start2.notified())
            .await
            .expect("任务 2 必须在毫秒级内被实际执行");

        for _ in 0..20 {
            let s = engine.snapshot().await;
            if s.tasks.iter().find(|t| t.id == t2_id).unwrap().state == TransferTaskState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            engine.snapshot().await.tasks.iter().find(|t| t.id == t2_id).unwrap().state,
            TransferTaskState::Completed
        );

        // 放行 t1 并调用 resume_task，验证暂停后恢复也能正常跑完
        hold1.store(0, Ordering::SeqCst);
        engine.resume_task(&t1_id).await.expect("resume t1");
        for _ in 0..30 {
            let s = engine.snapshot().await;
            if s.tasks.iter().find(|t| t.id == t1_id).unwrap().state == TransferTaskState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            engine.snapshot().await.tasks.iter().find(|t| t.id == t1_id).unwrap().state,
            TransferTaskState::Completed
        );
        let _ = std::fs::remove_dir_all(&test_root);
    }

    #[tokio::test]
    async fn test_enqueue_local_upload_paths_file_and_folder_planning() {
        let paths = isolated_test_paths("local_upload");
        let test_root = paths.release_dir.clone();
        let temp_root = paths.temp_dir.join("unit_test_local_upload");
        let _ = tokio::fs::remove_dir_all(&temp_root).await;
        tokio::fs::create_dir_all(temp_root.join("桌面文件夹"))
            .await
            .unwrap();
        let sample_file = temp_root.join("桌面测试文档.pdf");
        tokio::fs::write(&sample_file, vec![42u8; 4096]).await.unwrap();
        tokio::fs::write(temp_root.join("桌面文件夹").join("child.txt"), b"hello")
            .await
            .unwrap();
        let staged_temp = temp_root.join("staged_mobile_chunk.mp4");
        tokio::fs::write(&staged_temp, vec![9u8; 2048]).await.unwrap();

        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths.clone(), cfg, px)));
        let engine = Arc::new(TransferEngine::new(mgr, 1));

        // 根目录 "/" 必须拦截
        let root_err = engine
            .enqueue_local_upload_paths(
                vec![sample_file.to_string_lossy().to_string()],
                "/".to_string(),
                ConflictPolicy::Rename,
                false,
            )
            .await;
        assert!(root_err.is_err());

        // 占用唯一槽位，使后续入队保持 Queued 以便精确核验任务规划属性
        let hold = Arc::new(AtomicUsize::new(1));
        let started = Arc::new(tokio::sync::Notify::new());
        let (blocker_id, _) = engine
            .enqueue_external_job(
                "blocker.bin".to_string(),
                "test".to_string(),
                "/quark/RecordingMedia".to_string(),
                CloudDriveKind::Other,
                100,
                false,
                1,
                ConflictPolicy::Rename,
                Arc::new(PreemptTestRunner {
                    hold_open: hold.clone(),
                    started_notify: started.clone(),
                }),
            )
            .await
            .unwrap();
        started.notified().await;

        // 测试桌面文件 + 桌面文件夹入队
        let snap = engine
            .enqueue_local_upload_paths(
                vec![
                    sample_file.to_string_lossy().to_string(),
                    temp_root.join("桌面文件夹").to_string_lossy().to_string(),
                ],
                "/quark/RecordingMedia".to_string(),
                ConflictPolicy::Rename,
                false,
            )
            .await
            .expect("enqueue desktop file & folder");

        let file_task = snap
            .tasks
            .iter()
            .find(|t| t.name == "桌面测试文档.pdf")
            .expect("file task present");
        assert!(!file_task.is_dir);
        assert_eq!(file_task.total_bytes, 4096);
        assert!(file_task.src_path.starts_with("local://"));

        let folder_task = snap
            .tasks
            .iter()
            .find(|t| t.name == "桌面文件夹")
            .expect("folder task present");
        assert!(folder_task.is_dir);
        assert_eq!(folder_task.dst_full_path, "/quark/RecordingMedia/桌面文件夹");

        // 测试移动端/Web 分块暂存文件迁移至受控沙箱并在取消后自动清理
        let snap2 = engine
            .enqueue_local_upload_paths(
                vec![staged_temp.to_string_lossy().to_string()],
                "/quark/RecordingMedia".to_string(),
                ConflictPolicy::Rename,
                true,
            )
            .await
            .expect("enqueue staged temp");
        assert!(
            !staged_temp.exists(),
            "暂存原文件应已被原子迁移进 local_job_<id> 沙箱"
        );
        let staged_task = snap2
            .tasks
            .iter()
            .find(|t| t.name == "staged_mobile_chunk.mp4")
            .expect("staged task present");
        let sandbox_dir = paths.temp_dir.join(format!("local_job_{}", staged_task.id));
        assert!(sandbox_dir.exists());

        // 取消全部测试任务并验证受控沙箱自动清理
        let _ = engine.cancel_task(&file_task.id).await;
        let _ = engine.cancel_task(&folder_task.id).await;
        let _ = engine.cancel_task(&staged_task.id).await;
        hold.store(0, Ordering::SeqCst);
        let _ = engine.cancel_task(&blocker_id).await;

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!sandbox_dir.exists(), "取消任务后 local_job 沙箱应被自动清理");
        let _ = tokio::fs::remove_dir_all(&temp_root).await;
        let _ = tokio::fs::remove_dir_all(&test_root).await;
    }

    #[test]
    fn test_pc_bug_029_custom_mount_name_triggers_gdrive_standby_wake() {
        let standby = vec!["/166".to_string(), "/gdrive166".to_string()];
        assert!(TransferEngine::should_wake_standby_for_path("/166/Videos", &standby));
        assert!(TransferEngine::should_wake_standby_for_path("/166", &standby));
        assert!(TransferEngine::should_wake_standby_for_path("/GDRIVE166/Sub", &standby));
        assert!(!TransferEngine::should_wake_standby_for_path("/quark/Videos", &standby));
        assert!(!TransferEngine::should_wake_standby_for_path("/166", &[]));
    }
}
