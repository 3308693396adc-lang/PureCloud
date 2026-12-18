//! PureCloud 网盘内压缩包在线解析浏览 & 解压并保存到网盘核心模块（PC-BUG-009）
//!
//! 双轨架构：
//! - **轨道 A（`.zip` 零整包下载远程秒解析）**：基于 `MediaGateway::read_file_range` 封装带分页缓存的
//!   `RemoteRangeSeekReader` (`Read + Seek`)，只需拉取末尾 EOCD + Central Directory 即可秒出数 GB 压缩包的
//!   完整目录树，支持自动识别 UTF-8 / GB18030 中文文件名（防乱码）、单文件精准 Range 在线预览与加密密码解压；
//! - 顺序归档和不支持 Range 的 ZIP 使用本次操作的临时副本，完成后清理；
//! - 校验条目路径和文件数，限制单次本地下载的压缩包大小；
//!   解压任务通过 `TransferEngine::enqueue_external_job` 接入中转栏后台队列，并发写回目标网盘并自动清理沙箱。

use crate::cloud_export::sanitize_cross_cloud_name;
use crate::fs_ops::{join_cloud_path, normalize_cloud_path};
use crate::media_gateway::MediaGateway;
use crate::openlist::OpenListManager;
use crate::storage::CloudDriveKind;
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferQueueSnapshot,
    TransferTaskState,
};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{watch, Mutex};

const MAX_ARCHIVE_ENTRIES: usize = 20_000;
const MAX_CACHE_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
const REMOTE_PAGE_SIZE: u64 = 256 * 1024; // 远程 Range 读取页大小 256 KB
const REMOTE_MAX_CACHED_PAGES: usize = 32; // 单次会话最多缓 8 MB 页

fn check_archive_entry_count(count: usize) -> Result<usize, String> {
    if count > MAX_ARCHIVE_ENTRIES {
        return Err(format!("压缩包超过 {MAX_ARCHIVE_ENTRIES} 个条目的处理上限"));
    }
    Ok(count)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormatKind {
    Zip,
    Tar,
    TarGz,
    SevenZ,
}

impl ArchiveFormatKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::SevenZ => "7Z",
        }
    }
}

pub fn detect_archive_format_by_name(name: &str) -> Result<ArchiveFormatKind, String> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.ends_with(".zip") || lower.ends_with(".cbz") {
        Ok(ArchiveFormatKind::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Ok(ArchiveFormatKind::TarGz)
    } else if lower.ends_with(".tar") {
        Ok(ArchiveFormatKind::Tar)
    } else if lower.ends_with(".7z") {
        Ok(ArchiveFormatKind::SevenZ)
    } else if lower.ends_with(".rar") {
        Err("暂不支持 RAR 专有格式直接在线解压（建议在桌面转换为 ZIP / 7Z / TAR.GZ 后上传，或下载后用专业工具打开）".to_string())
    } else {
        Err(format!(
            "暂不支持解析该压缩包格式: {name}（支持 ZIP / 7Z / TAR / TAR.GZ / TGZ）"
        ))
    }
}

/// 严格防 Zip Slip 路径穿越清洗函数（纯函数，受回归单测保护）：
/// 统一分隔符、拒绝 `..`、盘符、空字节与非法控制字符，返回干净的相对 POSIX 路径。
pub fn sanitize_archive_entry_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let raw_trimmed = normalized.trim();
    // 严格拦截任何绝对路径（如 /etc/passwd 或 \Windows\...）防止 Zip Slip 覆盖
    if raw_trimmed.is_empty() || raw_trimmed.starts_with('/') {
        return None;
    }
    let trimmed = raw_trimmed;

    let mut clean_parts: Vec<String> = Vec::new();
    for seg in trimmed.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            return None;
        }
        // 拦截 Windows 绝对盘符前缀（如 C:）
        if clean_parts.is_empty() && s.len() >= 2 && s.as_bytes()[1] == b':' {
            return None;
        }
        let safe_seg = sanitize_cross_cloud_name(s);
        if safe_seg.is_empty() || safe_seg == "." || safe_seg == ".." {
            return None;
        }
        clean_parts.push(safe_seg);
    }

    if clean_parts.is_empty() {
        return None;
    }
    Some(clean_parts.join("/"))
}

/// 智能解码 ZIP 原始文件名（优先 UTF-8，若含 Windows 压缩包 GBK/GB18030 字节则自动按 GB18030 解码杜绝中文乱码）
pub fn decode_zip_raw_name(raw_bytes: &[u8]) -> String {
    if let Ok(utf8) = std::str::from_utf8(raw_bytes) {
        return utf8.to_string();
    }
    let (decoded, _, _) = encoding_rs::GB18030.decode(raw_bytes);
    decoded.into_owned()
}

pub fn archive_default_folder_stem(archive_name: &str) -> String {
    let lower = archive_name.to_ascii_lowercase();
    let stem = if lower.ends_with(".tar.gz") && archive_name.len() > 7 {
        &archive_name[..archive_name.len() - 7]
    } else if let Some((base, _)) = archive_name.rsplit_once('.') {
        base
    } else {
        archive_name
    };
    let clean = sanitize_cross_cloud_name(stem.trim());
    if clean.is_empty() {
        "解压文件".to_string()
    } else {
        clean
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntryDto {
    pub path: String,
    pub name: String,
    pub parent_dir: String,
    pub is_dir: bool,
    pub size: u64,
    pub compressed_size: u64,
    pub encrypted: bool,
    pub modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveInspectResult {
    pub archive_path: String,
    pub archive_name: String,
    pub format: String,
    pub remote_range_browsed: bool,
    pub archive_size: u64,
    pub total_files: usize,
    pub total_dirs: usize,
    pub total_uncompressed_size: u64,
    pub has_encrypted_entries: bool,
    pub default_subfolder_name: String,
    pub entries: Vec<ArchiveEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntryPreviewResult {
    pub entry_path: String,
    pub file_name: String,
    pub size: u64,
    pub kind: String, // "text" | "image" | "binary"
    pub mime: String,
    pub text_content: Option<String>,
    pub data_uri: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveExtractSubmitResult {
    pub task_id: String,
    pub target_dir: String,
    pub message: String,
    pub queue: TransferQueueSnapshot,
}

/// 基于 `MediaGateway::read_file_range` 的零整包下载 `Read + Seek` 适配器（供 `zip::ZipArchive` 直接远程浏览数 GB ZIP 包）
struct RemoteRangeSeekReader {
    rt_handle: tokio::runtime::Handle,
    gateway: Arc<MediaGateway>,
    cloud_path: String,
    total_size: u64,
    etag: Option<reqwest::header::HeaderValue>,
    cancel: Arc<AtomicBool>,
    pos: u64,
    pages: HashMap<u64, Bytes>,
    page_order: Vec<u64>,
}

impl RemoteRangeSeekReader {
    fn new(
        rt_handle: tokio::runtime::Handle,
        gateway: Arc<MediaGateway>,
        cloud_path: String,
        total_size: u64,
        etag: Option<reqwest::header::HeaderValue>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            rt_handle,
            gateway,
            cloud_path,
            total_size,
            etag,
            cancel,
            pos: 0,
            pages: HashMap::new(),
            page_order: Vec::new(),
        }
    }

    fn fetch_page(&mut self, page_idx: u64) -> std::io::Result<Bytes> {
        if let Some(hit) = self.pages.get(&page_idx) {
            return Ok(hit.clone());
        }
        let start = page_idx * REMOTE_PAGE_SIZE;
        if start >= self.total_size {
            return Ok(Bytes::new());
        }
        let end = (start + REMOTE_PAGE_SIZE - 1).min(self.total_size - 1);
        let bytes = self
            .rt_handle
            .block_on(self.gateway.read_file_range(
                &self.cloud_path,
                start,
                end,
                self.total_size,
                self.etag.as_ref(),
                &self.cancel,
            ))
            .map_err(std::io::Error::other)?;

        if self.page_order.len() >= REMOTE_MAX_CACHED_PAGES {
            let evict = self.page_order.remove(0);
            self.pages.remove(&evict);
        }
        self.pages.insert(page_idx, bytes.clone());
        self.page_order.push(page_idx);
        Ok(bytes)
    }
}

impl Read for RemoteRangeSeekReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.total_size || buf.is_empty() {
            return Ok(0);
        }
        let mut total_read = 0usize;
        while total_read < buf.len() && self.pos < self.total_size {
            let page_idx = self.pos / REMOTE_PAGE_SIZE;
            let offset_in_page = (self.pos % REMOTE_PAGE_SIZE) as usize;
            let page = self.fetch_page(page_idx)?;
            if offset_in_page >= page.len() {
                break;
            }
            let avail = page.len() - offset_in_page;
            let take = avail.min(buf.len() - total_read);
            buf[total_read..total_read + take]
                .copy_from_slice(&page[offset_in_page..offset_in_page + take]);
            total_read += take;
            self.pos += take as u64;
        }
        Ok(total_read)
    }
}

impl Seek for RemoteRangeSeekReader {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let next: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(delta) => self.total_size as i128 + delta as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek before start of archive",
            ));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

fn split_entry_parent_and_name(clean_rel: &str) -> (String, String) {
    match clean_rel.rsplit_once('/') {
        Some((p, n)) => (p.to_string(), n.to_string()),
        None => (String::new(), clean_rel.to_string()),
    }
}

pub(crate) fn build_normalized_entries_with_dirs(
    raw_entries: Vec<ArchiveEntryDto>,
) -> (Vec<ArchiveEntryDto>, usize, usize, u64, bool) {
    let mut by_path: BTreeMap<String, ArchiveEntryDto> = BTreeMap::new();
    let mut has_encrypted = false;

    for item in raw_entries {
        if item.encrypted {
            has_encrypted = true;
        }
        // 自动补齐隐式父目录节点（许多 ZIP/7Z 不单独写目录条目）
        let mut cur = item.parent_dir.as_str();
        while !cur.is_empty() {
            if !by_path.contains_key(cur) {
                let (gp, gn) = split_entry_parent_and_name(cur);
                by_path.insert(
                    cur.to_string(),
                    ArchiveEntryDto {
                        path: cur.to_string(),
                        name: gn,
                        parent_dir: gp,
                        is_dir: true,
                        size: 0,
                        compressed_size: 0,
                        encrypted: false,
                        modified: String::new(),
                    },
                );
            }
            cur = match cur.rsplit_once('/') {
                Some((p, _)) => p,
                None => "",
            };
        }
        by_path.insert(item.path.clone(), item);
    }

    let mut total_files = 0usize;
    let mut total_dirs = 0usize;
    let mut total_uncompressed = 0u64;
    let mut list: Vec<ArchiveEntryDto> = by_path.into_values().collect();
    list.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });

    for e in &list {
        if e.is_dir {
            total_dirs += 1;
        } else {
            total_files += 1;
            total_uncompressed = total_uncompressed.saturating_add(e.size);
        }
    }
    (
        list,
        total_files,
        total_dirs,
        total_uncompressed,
        has_encrypted,
    )
}

pub(crate) fn inspect_zip_reader<R: Read + Seek>(
    reader: R,
) -> Result<Vec<ArchiveEntryDto>, String> {
    let mut archive =
        zip::ZipArchive::new(reader).map_err(|e| format!("解析 ZIP 中央目录失败: {e}"))?;
    let count = check_archive_entry_count(archive.len())?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let file = archive
            .by_index_raw(i)
            .map_err(|e| format!("读取 ZIP 第 {i} 个条目头失败: {e}"))?;
        let raw_name = decode_zip_raw_name(file.name_raw());
        let is_dir = file.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let Some(clean_path) = sanitize_archive_entry_path(&raw_name) else {
            continue;
        };
        let (parent_dir, name) = split_entry_parent_and_name(&clean_path);
        let modified = file
            .last_modified()
            .map(|dt| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}",
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    dt.hour(),
                    dt.minute()
                )
            })
            .unwrap_or_default();
        out.push(ArchiveEntryDto {
            path: clean_path,
            name,
            parent_dir,
            is_dir,
            size: if is_dir { 0 } else { file.size() },
            compressed_size: if is_dir { 0 } else { file.compressed_size() },
            encrypted: file.encrypted(),
            modified,
        });
    }
    Ok(out)
}

pub(crate) fn read_zip_entry_bytes<R: Read + Seek>(
    reader: R,
    target_clean_path: &str,
    password: Option<&str>,
    max_bytes: usize,
) -> Result<(Vec<u8>, u64, bool), String> {
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| format!("打开 ZIP 失败: {e}"))?;
    let count = check_archive_entry_count(archive.len())?;
    let mut matched_idx: Option<usize> = None;
    for i in 0..count {
        let f = archive
            .by_index_raw(i)
            .map_err(|e| format!("读取 ZIP 条目索引失败: {e}"))?;
        let raw_name = decode_zip_raw_name(f.name_raw());
        if let Some(clean) = sanitize_archive_entry_path(&raw_name) {
            if clean == target_clean_path {
                matched_idx = Some(i);
                break;
            }
        }
    }
    let idx = matched_idx.ok_or_else(|| format!("压缩包内未找到文件: {target_clean_path}"))?;
    let mut entry = if let Some(pwd) = password.filter(|s| !s.is_empty()) {
        archive
            .by_index_decrypt(idx, pwd.as_bytes())
            .map_err(|e| format!("密码不正确或解密 ZIP 条目失败: {e}"))?
    } else {
        archive.by_index(idx).map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("password") {
                "该压缩包已加密，请先输入解压密码".to_string()
            } else {
                format!("读取 ZIP 条目失败: {msg}")
            }
        })?
    };

    let full_size = entry.size();
    let limit = max_bytes.saturating_add(1);
    let mut out = Vec::with_capacity((full_size as usize).min(max_bytes));
    let mut limited = (&mut entry).take(limit as u64);
    limited
        .read_to_end(&mut out)
        .map_err(|e| format!("解压 ZIP 条目数据失败（请检查密码是否正确）: {e}"))?;
    let truncated = out.len() > max_bytes;
    if truncated {
        out.truncate(max_bytes);
    }
    Ok((out, full_size, truncated))
}

pub(crate) fn inspect_local_tar(
    path: &Path,
    gzipped: bool,
) -> Result<Vec<ArchiveEntryDto>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("打开 TAR 缓存失败: {e}"))?;
    let mut out = Vec::new();
    let mut collect = |mut ar: tar::Archive<Box<dyn Read>>| -> Result<(), String> {
        let entries = ar
            .entries()
            .map_err(|e| format!("遍历 TAR 条目失败: {e}"))?;
        for (index, entry_res) in entries.enumerate() {
            check_archive_entry_count(index + 1)?;
            let entry = entry_res.map_err(|e| format!("读取 TAR 条目头失败: {e}"))?;
            let p_str = entry
                .path()
                .map_err(|e| format!("解析 TAR 路径失败: {e}"))?
                .to_string_lossy()
                .into_owned();
            let is_dir = entry.header().entry_type().is_dir();
            let Some(clean_path) = sanitize_archive_entry_path(&p_str) else {
                continue;
            };
            let (parent_dir, name) = split_entry_parent_and_name(&clean_path);
            let size = if is_dir { 0 } else { entry.size() };
            out.push(ArchiveEntryDto {
                path: clean_path,
                name,
                parent_dir,
                is_dir,
                size,
                compressed_size: size,
                encrypted: false,
                modified: String::new(),
            });
        }
        Ok(())
    };
    let boxed: Box<dyn Read> = if gzipped {
        Box::new(flate2::read::GzDecoder::new(f))
    } else {
        Box::new(f)
    };
    collect(tar::Archive::new(boxed))?;
    Ok(out)
}

pub(crate) fn read_local_tar_entry_bytes(
    path: &Path,
    gzipped: bool,
    target_clean_path: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, u64, bool), String> {
    let f = std::fs::File::open(path).map_err(|e| format!("打开 TAR 缓存失败: {e}"))?;
    let boxed: Box<dyn Read> = if gzipped {
        Box::new(flate2::read::GzDecoder::new(f))
    } else {
        Box::new(f)
    };
    let mut ar = tar::Archive::new(boxed);
    let entries = ar
        .entries()
        .map_err(|e| format!("遍历 TAR 条目失败: {e}"))?;
    for (index, entry_res) in entries.enumerate() {
        check_archive_entry_count(index + 1)?;
        let mut entry = entry_res.map_err(|e| format!("读取 TAR 条目失败: {e}"))?;
        let p_str = entry
            .path()
            .map_err(|e| format!("解析 TAR 路径失败: {e}"))?
            .to_string_lossy()
            .into_owned();
        if let Some(clean) = sanitize_archive_entry_path(&p_str) {
            if clean == target_clean_path {
                let full_size = entry.size();
                let mut out = Vec::with_capacity((full_size as usize).min(max_bytes));
                (&mut entry)
                    .take((max_bytes + 1) as u64)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("读取 TAR 内容失败: {e}"))?;
                let truncated = out.len() > max_bytes;
                if truncated {
                    out.truncate(max_bytes);
                }
                return Ok((out, full_size, truncated));
            }
        }
    }
    Err(format!("压缩包内未找到文件: {target_clean_path}"))
}

fn inspect_local_7z(path: &Path, password: Option<&str>) -> Result<Vec<ArchiveEntryDto>, String> {
    let pwd = password
        .filter(|s| !s.is_empty())
        .map(sevenz_rust::Password::from)
        .unwrap_or_else(sevenz_rust::Password::empty);
    let reader = sevenz_rust::SevenZReader::open(path, pwd)
        .map_err(|e| format!("打开 7Z 压缩包失败（若已加密请先输入密码）: {e}"))?;
    let mut out = Vec::new();
    check_archive_entry_count(reader.archive().files.len())?;
    for entry in &reader.archive().files {
        let is_dir = entry.is_directory();
        let Some(clean_path) = sanitize_archive_entry_path(entry.name()) else {
            continue;
        };
        let (parent_dir, name) = split_entry_parent_and_name(&clean_path);
        out.push(ArchiveEntryDto {
            path: clean_path,
            name,
            parent_dir,
            is_dir,
            size: if is_dir { 0 } else { entry.size() },
            compressed_size: 0,
            encrypted: false,
            modified: String::new(),
        });
    }
    Ok(out)
}

fn read_local_7z_entry_bytes(
    path: &Path,
    target_clean_path: &str,
    password: Option<&str>,
    max_bytes: usize,
) -> Result<(Vec<u8>, u64, bool), String> {
    let pwd = password
        .filter(|s| !s.is_empty())
        .map(sevenz_rust::Password::from)
        .unwrap_or_else(sevenz_rust::Password::empty);
    let mut reader = sevenz_rust::SevenZReader::open(path, pwd)
        .map_err(|e| format!("打开 7Z 压缩包失败（请检查密码）: {e}"))?;
    check_archive_entry_count(reader.archive().files.len())?;
    let mut found: Option<(Vec<u8>, u64, bool)> = None;
    reader
        .for_each_entries(|entry, r| {
            if let Some(clean) = sanitize_archive_entry_path(entry.name()) {
                if clean == target_clean_path && !entry.is_directory() {
                    let full_size = entry.size();
                    let mut out = Vec::with_capacity((full_size as usize).min(max_bytes));
                    r.take((max_bytes + 1) as u64).read_to_end(&mut out)?;
                    let truncated = out.len() > max_bytes;
                    if truncated {
                        out.truncate(max_bytes);
                    }
                    found = Some((out, full_size, truncated));
                    return Ok(false);
                }
            }
            // 跳读其他文件以保持 7Z 固实块解密游标推进
            std::io::copy(r, &mut std::io::sink())?;
            Ok(true)
        })
        .map_err(|e| format!("解压 7Z 条目失败（请确认密码是否正确）: {e}"))?;
    found.ok_or_else(|| format!("压缩包内未找到文件: {target_clean_path}"))
}

/// 每次需要顺序读取时下载当前源文件，临时副本只在本次操作内有效。
struct TemporaryArchive {
    temporary: bool,
    path: PathBuf,
    size: u64,
}

impl Drop for TemporaryArchive {
    fn drop(&mut self) {
        if self.temporary { let _ = std::fs::remove_file(&self.path); }
    }
}

async fn download_archive(
    manager: &Arc<Mutex<OpenListManager>>,
    cloud_path: &str,
    ext: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<TemporaryArchive, String> {
    if cloud_path.starts_with(crate::library_cache::PREFIX) {
        let root = manager.lock().await.paths.data_dir.clone();
        let path = crate::library_cache::resolve(&root, cloud_path).ok_or("离线路径无效")?;
        let size = tokio::fs::metadata(&path).await.map_err(|_| "找不到离线副本")?.len();
        return Ok(TemporaryArchive { path, size, temporary: false });
    }
    let (client, base_url, token, effective_proxy, temp_dir) = {
        let mut mgr = manager.lock().await;
        let (client, url, token) = mgr.client_and_credentials().await?;
        (
            client,
            url,
            token,
            mgr.resolved_proxy.effective_proxy.clone(),
            mgr.paths.temp_dir.clone(),
        )
    };
    let drive_kind = CloudDriveKind::from_driver_or_path("", cloud_path);
    let spec = crate::fast_transfer::resolve_cloud_download_spec(
        &client,
        &base_url,
        &token,
        cloud_path,
        &drive_kind,
    )
    .await?;
    if spec.exact_size > MAX_CACHE_DOWNLOAD_BYTES {
        return Err(format!(
            "该压缩包体积 ({:.1} MiB) 超出本地临时副本上限 (1024 MiB)，大文件 ZIP 需要源端支持区间读取",
            spec.exact_size as f64 / 1_048_576.0
        ));
    }

    let work_dir = temp_dir.join("archive_cache");
    tokio::fs::create_dir_all(&work_dir)
        .await
        .map_err(|e| format!("创建压缩包临时目录失败: {e}"))?;
    let path = work_dir.join(format!("current-{:016x}.{ext}", rand::random::<u64>()));
    let cloud_path = cloud_path.to_string();
    let size = crate::fast_transfer::download_direct_url_to_local_multi_range(
        spec,
        effective_proxy.as_deref(),
        &path,
        6,
        cancel,
        move || {
            let client = client.clone();
            let base_url = base_url.clone();
            let token = token.clone();
            let cloud_path = cloud_path.clone();
            let drive_kind = drive_kind.clone();
            async move {
                crate::fast_transfer::resolve_cloud_download_spec(
                    &client,
                    &base_url,
                    &token,
                    &cloud_path,
                    &drive_kind,
                )
                .await
            }
        },
        |_| {},
    )
    .await?;
    Ok(TemporaryArchive { path, size, temporary: true })
}

trait ZipInput: Read + Seek {}
impl<T: Read + Seek> ZipInput for T {}

#[derive(Clone, Copy, PartialEq)]
enum ZipMode {
    PreferLocal,
    PreferRanges,
    RequireRanges,
}

fn preview_mode(range_only: bool) -> ZipMode {
    if range_only { ZipMode::RequireRanges } else { ZipMode::PreferRanges }
}

async fn with_zip_source<T, F>(
    manager: &Arc<Mutex<OpenListManager>>,
    gateway: &Arc<MediaGateway>,
    path: &str,
    mode: ZipMode,
    cancel: &Arc<AtomicBool>,
    use_source: F,
) -> Result<(T, u64, bool), String>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn ZipInput) -> Result<T, String> + Send + 'static,
{
    let remote = gateway
        .probe_archive_ranges(path)
        .await
        .ok()
        .filter(|(size, _)| mode != ZipMode::PreferLocal || *size > MAX_CACHE_DOWNLOAD_BYTES);
    if let Some((size, etag)) = remote {
        let runtime = tokio::runtime::Handle::current();
        let gateway = gateway.clone();
        let path = path.to_string();
        let cancel = cancel.clone();
        let value = tokio::task::spawn_blocking(move || {
            let mut reader = RemoteRangeSeekReader::new(runtime, gateway, path, size, etag, cancel);
            use_source(&mut reader)
        })
        .await
        .map_err(|e| format!("读取远程 ZIP 失败: {e}"))??;
        return Ok((value, size, true));
    }

    if mode == ZipMode::RequireRanges && !path.starts_with(crate::library_cache::PREFIX) {
        return Err("ARCHIVE_NEEDS_COPY".into());
    }
    let local = download_archive(manager, path, "zip", cancel).await?;
    let size = local.size;
    let value = tokio::task::spawn_blocking(move || {
        let mut file =
            std::fs::File::open(&local.path).map_err(|e| format!("打开 ZIP 临时副本失败: {e}"))?;
        use_source(&mut file)
    })
    .await
    .map_err(|e| format!("读取本地 ZIP 失败: {e}"))??;
    Ok((value, size, false))
}

/// 在线解析网盘内压缩包目录树（ZIP 优先零整包下载远程秒开；TAR/TGZ/7Z 高速多线程 Range 缓存解析）
pub async fn inspect_cloud_archive(
    manager: &Arc<Mutex<OpenListManager>>,
    gateway: &Arc<MediaGateway>,
    full_path: &str,
    password: Option<&str>,
    range_only: bool,
) -> Result<ArchiveInspectResult, String> {
    let clean_path = normalize_cloud_path(full_path);
    let archive_name = clean_path
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(&clean_path)
        .to_string();
    let format = detect_archive_format_by_name(&archive_name)?;

    let (raw_entries, archive_size, remote_range_browsed) = match format {
        ArchiveFormatKind::Zip => {
            let cancel = Arc::new(AtomicBool::new(false));
            with_zip_source(manager, gateway, &clean_path, preview_mode(range_only), &cancel, |reader| {
                inspect_zip_reader(reader)
            })
            .await?
        }
        ArchiveFormatKind::Tar | ArchiveFormatKind::TarGz => {
            let cancel = Arc::new(AtomicBool::new(false));
            let ext = if format == ArchiveFormatKind::TarGz {
                "tgz"
            } else {
                "tar"
            };
            let local = download_archive(manager, &clean_path, ext, &cancel).await?;
            let sz = local.size;
            let gzipped = format == ArchiveFormatKind::TarGz;
            let list = tokio::task::spawn_blocking(move || inspect_local_tar(&local.path, gzipped))
                .await
                .map_err(|e| format!("解析 TAR 异常: {e}"))??;
            (list, sz, false)
        }
        ArchiveFormatKind::SevenZ => {
            let cancel = Arc::new(AtomicBool::new(false));
            let local = download_archive(manager, &clean_path, "7z", &cancel).await?;
            let sz = local.size;
            let pwd_owned = password.map(str::to_string);
            let list = tokio::task::spawn_blocking(move || {
                inspect_local_7z(&local.path, pwd_owned.as_deref())
            })
            .await
            .map_err(|e| format!("解析 7Z 异常: {e}"))??;
            (list, sz, false)
        }
    };

    let (entries, total_files, total_dirs, total_uncompressed_size, has_encrypted_entries) =
        build_normalized_entries_with_dirs(raw_entries);

    Ok(ArchiveInspectResult {
        archive_path: clean_path,
        archive_name: archive_name.clone(),
        format: format.as_label().to_string(),
        remote_range_browsed,
        archive_size,
        total_files,
        total_dirs,
        total_uncompressed_size,
        has_encrypted_entries,
        default_subfolder_name: archive_default_folder_stem(&archive_name),
        entries,
    })
}

fn guess_entry_preview_kind(file_name: &str) -> (&'static str, &'static str) {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "webp" => ("image", "image/webp"),
        "gif" => ("image", "image/gif"),
        "svg" => ("image", "image/svg+xml"),
        "bmp" => ("image", "image/bmp"),
        "txt" | "md" | "markdown" | "json" | "yaml" | "yml" | "toml" | "xml" | "html" | "htm"
        | "css" | "js" | "jsx" | "ts" | "tsx" | "rs" | "py" | "go" | "java" | "kt" | "c"
        | "cpp" | "h" | "hpp" | "cs" | "sh" | "ps1" | "bat" | "sql" | "csv" | "log" | "ini"
        | "conf" | "env" | "gitignore" => ("text", "text/plain; charset=utf-8"),
        _ => ("binary", "application/octet-stream"),
    }
}

/// 在线速览压缩包内单个文件（ZIP 直接远程按条目 Range 解压，无需下载整包）
pub async fn preview_cloud_archive_entry(
    manager: &Arc<Mutex<OpenListManager>>,
    gateway: &Arc<MediaGateway>,
    archive_path: &str,
    entry_path: &str,
    password: Option<&str>,
    max_mb: usize,
    range_only: bool,
) -> Result<ArchiveEntryPreviewResult, String> {
    let clean_archive = normalize_cloud_path(archive_path);
    let clean_entry = sanitize_archive_entry_path(entry_path)
        .ok_or_else(|| "非法的压缩包内部文件路径".to_string())?;
    let archive_name = clean_archive
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(&clean_archive);
    let format = detect_archive_format_by_name(archive_name)?;
    let (_, file_name) = split_entry_parent_and_name(&clean_entry);
    let (kind, mime) = guess_entry_preview_kind(&file_name);
    let max_bytes = max_mb.clamp(1, 24) * 1024 * 1024;
    let pwd_owned = password.map(str::to_string);

    let (bytes, full_size, truncated) = match format {
        ArchiveFormatKind::Zip => {
            let cancel = Arc::new(AtomicBool::new(false));
            let entry = clean_entry.clone();
            let pwd = pwd_owned.clone();
            with_zip_source(
                manager,
                gateway,
                &clean_archive,
                preview_mode(range_only),
                &cancel,
                move |reader| read_zip_entry_bytes(reader, &entry, pwd.as_deref(), max_bytes),
            )
            .await?
            .0
        }
        ArchiveFormatKind::Tar | ArchiveFormatKind::TarGz => {
            let cancel = Arc::new(AtomicBool::new(false));
            let ext = if format == ArchiveFormatKind::TarGz {
                "tgz"
            } else {
                "tar"
            };
            let local = download_archive(manager, &clean_archive, ext, &cancel).await?;
            let gzipped = format == ArchiveFormatKind::TarGz;
            let entry_c = clean_entry.clone();
            tokio::task::spawn_blocking(move || {
                read_local_tar_entry_bytes(&local.path, gzipped, &entry_c, max_bytes)
            })
            .await
            .map_err(|e| format!("预览 TAR 条目异常: {e}"))??
        }
        ArchiveFormatKind::SevenZ => {
            let cancel = Arc::new(AtomicBool::new(false));
            let local = download_archive(manager, &clean_archive, "7z", &cancel).await?;
            let entry_c = clean_entry.clone();
            let pwd_c = pwd_owned.clone();
            tokio::task::spawn_blocking(move || {
                read_local_7z_entry_bytes(&local.path, &entry_c, pwd_c.as_deref(), max_bytes)
            })
            .await
            .map_err(|e| format!("预览 7Z 条目异常: {e}"))??
        }
    };

    if kind == "image" {
        if truncated {
            return Ok(ArchiveEntryPreviewResult {
                entry_path: clean_entry,
                file_name,
                size: full_size,
                kind: "binary".to_string(),
                mime: mime.to_string(),
                text_content: None,
                data_uri: None,
                truncated: true,
            });
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(ArchiveEntryPreviewResult {
            entry_path: clean_entry,
            file_name,
            size: full_size,
            kind: "image".to_string(),
            mime: mime.to_string(),
            text_content: None,
            data_uri: Some(format!("data:{mime};base64,{b64}")),
            truncated: false,
        });
    }

    if kind == "text" {
        let slice = &bytes[..bytes.len().min(512 * 1024)];
        let text = match std::str::from_utf8(slice) {
            Ok(s) => s.to_string(),
            Err(_) => encoding_rs::GB18030.decode(slice).0.into_owned(),
        };
        return Ok(ArchiveEntryPreviewResult {
            entry_path: clean_entry,
            file_name,
            size: full_size,
            kind: "text".to_string(),
            mime: mime.to_string(),
            text_content: Some(text),
            data_uri: None,
            truncated: truncated || bytes.len() > 512 * 1024,
        });
    }

    Ok(ArchiveEntryPreviewResult {
        entry_path: clean_entry,
        file_name,
        size: full_size,
        kind: "binary".to_string(),
        mime: mime.to_string(),
        text_content: None,
        data_uri: None,
        truncated,
    })
}

fn entry_matches_selection(clean_rel: &str, selected: &Option<HashSet<String>>) -> bool {
    let Some(sel) = selected else {
        return true;
    };
    if sel.contains(clean_rel) {
        return true;
    }
    for prefix in sel {
        if clean_rel.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    false
}

/// 后台解压并保存回目标网盘的执行器（接入 `TransferEngine::enqueue_external_job`）
struct ArchiveExtractRunner {
    manager: Arc<Mutex<OpenListManager>>,
    gateway: Arc<MediaGateway>,
    archive_path: String,
    format: ArchiveFormatKind,
    selected_entries: Option<HashSet<String>>,
    final_target_dir: String,
    conflict_policy: ConflictPolicy,
    password: Option<String>,
}

impl ExternalJobRunner for ArchiveExtractRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let temp_root = {
                let mgr = self.manager.lock().await;
                mgr.paths.temp_dir.clone()
            };
            let job_dir = temp_root.join(format!("archive_job_{task_id}"));
            let extract_dir = job_dir.join("extracted");
            tokio::fs::create_dir_all(&extract_dir)
                .await
                .map_err(|e| format!("创建解压工作沙箱失败: {e}"))?;

            let run_res: Result<TransferTaskState, String> = async {
                let cancel_flag = Arc::new(AtomicBool::new(false));
                if matches!(*ctrl_rx.borrow(), ControlSignal::Cancelled) {
                    return Ok(TransferTaskState::Cancelled);
                }

                engine
                    .update_external_progress(
                        task_id,
                        None,
                        Some(0),
                        Some(0),
                        Some(TransferTaskState::Transferring),
                        None,
                        None,
                        Some("正在读取压缩包并准备解压...".to_string()),
                        None,
                        true,
                    )
                    .await;

                // 阶段 1：解出目标文件至隔离沙箱（ZIP 勾选少量条目走远程 Range 按需解压，其余高速多线程下载后全量本地解压）
                let extracted_files: Vec<(String, PathBuf, u64)> = match self.format {
                    ArchiveFormatKind::Zip => {
                        let partial = self
                            .selected_entries
                            .as_ref()
                            .is_some_and(|s| s.len() <= 20);
                        let selection = self.selected_entries.clone();
                        let password = self.password.clone();
                        let dir = extract_dir.clone();
                        with_zip_source(
                            &self.manager,
                            &self.gateway,
                            &self.archive_path,
                            if partial { ZipMode::PreferRanges } else { ZipMode::PreferLocal },
                            &cancel_flag,
                            move |reader| {
                                extract_zip_reader_to_dir(
                                    reader,
                                    &selection,
                                    password.as_deref(),
                                    &dir,
                                )
                            },
                        )
                        .await?
                        .0
                    }
                    ArchiveFormatKind::Tar | ArchiveFormatKind::TarGz => {
                        let ext = if self.format == ArchiveFormatKind::TarGz {
                            "tgz"
                        } else {
                            "tar"
                        };
                        let local =
                            download_archive(&self.manager, &self.archive_path, ext, &cancel_flag)
                                .await?;
                        let gzipped = self.format == ArchiveFormatKind::TarGz;
                        let sel_c = self.selected_entries.clone();
                        let ext_dir_c = extract_dir.clone();
                        tokio::task::spawn_blocking(move || {
                            extract_tar_to_dir(&local.path, gzipped, &sel_c, &ext_dir_c)
                        })
                        .await
                        .map_err(|e| format!("解压 TAR 异常: {e}"))??
                    }
                    ArchiveFormatKind::SevenZ => {
                        let local =
                            download_archive(&self.manager, &self.archive_path, "7z", &cancel_flag)
                                .await?;
                        let sel_c = self.selected_entries.clone();
                        let pwd_c = self.password.clone();
                        let ext_dir_c = extract_dir.clone();
                        tokio::task::spawn_blocking(move || {
                            extract_7z_to_dir(&local.path, &sel_c, pwd_c.as_deref(), &ext_dir_c)
                        })
                        .await
                        .map_err(|e| format!("解压 7Z 异常: {e}"))??
                    }
                };

                if extracted_files.is_empty() {
                    return Err("未在压缩包中找到需要解压的文件".to_string());
                }

                let total_bytes: u64 = extracted_files.iter().map(|(_, _, sz)| *sz).sum();
                let total_count = extracted_files.len();

                // 阶段 2：先在目标网盘递归建好所有子目录（去重并按深度排序）
                engine
                    .ensure_remote_dir_recursive(&self.final_target_dir)
                    .await?;
                let mut rel_dirs: BTreeSet<String> = BTreeSet::new();
                for (rel_path, _, _) in &extracted_files {
                    if let Some((parent, _)) = rel_path.rsplit_once('/') {
                        if !parent.is_empty() {
                            rel_dirs.insert(parent.to_string());
                        }
                    }
                }
                let mut sorted_dirs: Vec<String> = rel_dirs.into_iter().collect();
                sorted_dirs.sort_by_key(|d| (d.matches('/').count(), d.len()));
                for rel_d in sorted_dirs {
                    if matches!(*ctrl_rx.borrow(), ControlSignal::Cancelled) {
                        return Ok(TransferTaskState::Cancelled);
                    }
                    let full_dir = join_cloud_path(&self.final_target_dir, &rel_d);
                    engine.ensure_remote_dir_recursive(&full_dir).await?;
                }

                engine
                    .update_external_progress(
                        task_id,
                        Some(total_bytes),
                        Some(0),
                        Some(0),
                        Some(TransferTaskState::Transferring),
                        None,
                        None,
                        Some(format!("已解出 {total_count} 个文件，正在高速写回网盘...")),
                        None,
                        true,
                    )
                    .await;

                // 阶段 3：并发高速上传回目标网盘（尊重全局并发配置，单任务最高 6 路并发写盘）
                let upload_conc = engine
                    .snapshot()
                    .await
                    .concurrency_limit
                    .clamp(2, 6)
                    .min(total_count.max(1));
                let done_bytes = Arc::new(AtomicU64::new(0));
                let done_files = Arc::new(AtomicU64::new(0));
                let task_id_owned = task_id.to_string();

                let results: Vec<Result<(), String>> = stream::iter(extracted_files)
                    .map(|(rel_path, local_path, file_size)| {
                        let eng_c = engine.clone();
                        let tid_c = task_id_owned.clone();
                        let dst_root_c = self.final_target_dir.clone();
                        let policy_c = self.conflict_policy;
                        let mut rx_c = ctrl_rx.clone();
                        let done_b_c = done_bytes.clone();
                        let done_f_c = done_files.clone();
                        async move {
                            let (parent_rel, fname) = split_entry_parent_and_name(&rel_path);
                            let dst_parent = if parent_rel.is_empty() {
                                dst_root_c
                            } else {
                                join_cloud_path(&dst_root_c, &parent_rel)
                            };
                            let base_now = done_b_c.load(Ordering::Relaxed);
                            let _ = eng_c
                                .stream_local_file_to_cloud_verified(
                                    &tid_c,
                                    &local_path,
                                    &dst_parent,
                                    &fname,
                                    policy_c,
                                    base_now,
                                    &mut rx_c,
                                )
                                .await?;
                            let _ = tokio::fs::remove_file(&local_path).await;
                            let new_b =
                                done_b_c.fetch_add(file_size, Ordering::Relaxed) + file_size;
                            let new_f = done_f_c.fetch_add(1, Ordering::Relaxed) + 1;
                            eng_c
                                .update_external_progress(
                                    &tid_c,
                                    Some(total_bytes),
                                    Some(new_b.min(total_bytes)),
                                    None,
                                    Some(TransferTaskState::Transferring),
                                    None,
                                    None,
                                    Some(format!("正在回存网盘 ({new_f}/{total_count}) · {fname}")),
                                    None,
                                    false,
                                )
                                .await;
                            Ok(())
                        }
                    })
                    .buffer_unordered(upload_conc)
                    .collect()
                    .await;

                for res in results {
                    res?;
                }

                engine
                    .update_external_progress(
                        task_id,
                        Some(total_bytes),
                        Some(total_bytes),
                        Some(0),
                        Some(TransferTaskState::Completed),
                        None,
                        None,
                        Some(format!(
                            "已解压 {total_count} 个文件并保存至 {}",
                            self.final_target_dir
                        )),
                        None,
                        true,
                    )
                    .await;
                Ok(TransferTaskState::Completed)
            }
            .await;

            let _ = tokio::fs::remove_dir_all(&job_dir).await;
            run_res
        })
    }
}

pub(crate) fn extract_zip_reader_to_dir<R: Read + Seek>(
    reader: R,
    selected: &Option<HashSet<String>>,
    password: Option<&str>,
    extract_dir: &Path,
) -> Result<Vec<(String, PathBuf, u64)>, String> {
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| format!("打开 ZIP 失败: {e}"))?;
    let count = check_archive_entry_count(archive.len())?;
    let mut extracted = Vec::new();

    for i in 0..count {
        let (clean_path, is_dir) = {
            let raw = archive
                .by_index_raw(i)
                .map_err(|e| format!("读取 ZIP 第 {i} 项元数据失败: {e}"))?;
            let raw_name = decode_zip_raw_name(raw.name_raw());
            let dir = raw.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
            let Some(clean) = sanitize_archive_entry_path(&raw_name) else {
                continue;
            };
            (clean, dir)
        };

        if is_dir || !entry_matches_selection(&clean_path, selected) {
            continue;
        }

        let mut entry = if let Some(pwd) = password.filter(|s| !s.is_empty()) {
            archive
                .by_index_decrypt(i, pwd.as_bytes())
                .map_err(|e| format!("密码不正确或解密失败 ({clean_path}): {e}"))?
        } else {
            archive.by_index(i).map_err(|e| {
                let msg = e.to_string();
                if msg.to_ascii_lowercase().contains("password") {
                    "该压缩包已加密，请输入正确解压密码后重试".to_string()
                } else {
                    format!("解压条目失败 ({clean_path}): {msg}")
                }
            })?
        };

        let out_path = extract_dir.join(format!("item_{i}.bin"));
        let mut out_file =
            std::fs::File::create(&out_path).map_err(|e| format!("创建临时解压文件失败: {e}"))?;
        let copied = std::io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("写出解压文件失败 ({clean_path}): {e}"))?;
        extracted.push((clean_path, out_path, copied));
    }

    Ok(extracted)
}

pub(crate) fn extract_tar_to_dir(
    local_tar: &Path,
    gzipped: bool,
    selected: &Option<HashSet<String>>,
    extract_dir: &Path,
) -> Result<Vec<(String, PathBuf, u64)>, String> {
    let f = std::fs::File::open(local_tar).map_err(|e| format!("打开 TAR 缓存失败: {e}"))?;
    let boxed: Box<dyn Read> = if gzipped {
        Box::new(flate2::read::GzDecoder::new(f))
    } else {
        Box::new(f)
    };
    let mut ar = tar::Archive::new(boxed);
    let entries = ar
        .entries()
        .map_err(|e| format!("遍历 TAR 条目失败: {e}"))?;
    let mut extracted = Vec::new();
    for (idx, entry_res) in entries.enumerate() {
        check_archive_entry_count(idx + 1)?;
        let mut entry = entry_res.map_err(|e| format!("读取 TAR 条目失败: {e}"))?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let p_str = entry
            .path()
            .map_err(|e| format!("解析 TAR 路径失败: {e}"))?
            .to_string_lossy()
            .into_owned();
        let Some(clean_path) = sanitize_archive_entry_path(&p_str) else {
            continue;
        };
        if !entry_matches_selection(&clean_path, selected) {
            continue;
        }
        let out_path = extract_dir.join(format!("tar_{idx}.bin"));
        let mut out_file =
            std::fs::File::create(&out_path).map_err(|e| format!("创建临时解压文件失败: {e}"))?;
        let copied = std::io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("写出 TAR 条目失败 ({clean_path}): {e}"))?;
        extracted.push((clean_path, out_path, copied));
    }
    Ok(extracted)
}

fn extract_7z_to_dir(
    local_7z: &Path,
    selected: &Option<HashSet<String>>,
    password: Option<&str>,
    extract_dir: &Path,
) -> Result<Vec<(String, PathBuf, u64)>, String> {
    let pwd = password
        .filter(|s| !s.is_empty())
        .map(sevenz_rust::Password::from)
        .unwrap_or_else(sevenz_rust::Password::empty);
    let mut reader = sevenz_rust::SevenZReader::open(local_7z, pwd)
        .map_err(|e| format!("打开 7Z 失败（请检查密码）: {e}"))?;
    check_archive_entry_count(reader.archive().files.len())?;
    let mut extracted = Vec::new();
    let mut seq = 0usize;
    reader
        .for_each_entries(|entry, r| {
            if entry.is_directory() {
                return Ok(true);
            }
            if let Some(clean_path) = sanitize_archive_entry_path(entry.name()) {
                if entry_matches_selection(&clean_path, selected) {
                    let out_path = extract_dir.join(format!("sz_{seq}.bin"));
                    seq += 1;
                    let mut out_file = std::fs::File::create(&out_path)?;
                    let copied = std::io::copy(r, &mut out_file)?;
                    extracted.push((clean_path, out_path, copied));
                    return Ok(true);
                }
            }
            std::io::copy(r, &mut std::io::sink())?;
            Ok(true)
        })
        .map_err(|e| format!("解压 7Z 失败（请确认密码是否正确）: {e}"))?;
    Ok(extracted)
}

/// 「压缩包在线解压并保存到网盘」提交请求参数
#[derive(Debug, Clone)]
pub struct ArchiveExtractRequest {
    pub archive_path: String,
    pub entry_paths: Option<Vec<String>>,
    pub target_dir: String,
    pub create_subfolder: bool,
    pub conflict_policy: ConflictPolicy,
    pub password: Option<String>,
}

/// 提交「压缩包在线解压并保存到网盘」后台任务至 `TransferEngine`
pub async fn submit_archive_extract_to_cloud(
    manager: &Arc<Mutex<OpenListManager>>,
    gateway: &Arc<MediaGateway>,
    transfer_engine: &Arc<TransferEngine>,
    req: ArchiveExtractRequest,
) -> Result<ArchiveExtractSubmitResult, String> {
    let ArchiveExtractRequest {
        archive_path,
        entry_paths,
        target_dir,
        create_subfolder,
        conflict_policy,
        password,
    } = req;
    let clean_archive = normalize_cloud_path(&archive_path);
    let archive_name = clean_archive
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(&clean_archive)
        .to_string();
    let format = detect_archive_format_by_name(&archive_name)?;

    let clean_target = normalize_cloud_path(&target_dir);
    if clean_target == "/" || clean_target.is_empty() {
        return Err("请先选择有效的目标网盘目录".to_string());
    }

    let final_target_dir = if create_subfolder {
        let stem = archive_default_folder_stem(&archive_name);
        join_cloud_path(&clean_target, &stem)
    } else {
        clean_target.clone()
    };

    let selected_set: Option<HashSet<String>> = entry_paths.and_then(|list| {
        let clean: HashSet<String> = list
            .into_iter()
            .filter_map(|p| sanitize_archive_entry_path(&p))
            .collect();
        if clean.is_empty() {
            None
        } else {
            Some(clean)
        }
    });

    let display_name = match &selected_set {
        Some(sel) => format!("解压 {}（已选 {} 项）", archive_name, sel.len()),
        None => format!("解压 {}", archive_name),
    };

    let src_drive = CloudDriveKind::from_driver_or_path("", &clean_archive);
    let sub_files_hint = selected_set.as_ref().map(|s| s.len()).unwrap_or(0);
    let runner = ArchiveExtractRunner {
        manager: manager.clone(),
        gateway: gateway.clone(),
        archive_path: clean_archive.clone(),
        format,
        selected_entries: selected_set,
        final_target_dir: final_target_dir.clone(),
        conflict_policy,
        password,
    };

    let (task_id, queue) = transfer_engine
        .enqueue_external_job(
            display_name,
            clean_archive,
            final_target_dir.clone(),
            src_drive,
            0,
            true,
            sub_files_hint,
            conflict_policy,
            Arc::new(runner),
        )
        .await?;

    Ok(ArchiveExtractSubmitResult {
        task_id,
        target_dir: final_target_dir.clone(),
        message: format!("已加入后台解压队列，将保存至 {final_target_dir}"),
        queue,
    })
}
