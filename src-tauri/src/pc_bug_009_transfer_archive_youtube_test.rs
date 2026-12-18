//! PC-BUG-009 回归测试：
//! 1. Android 共享目录跨 `<dataDir>/openlist` 与 `<filesDir>/openlist` 发现 YouTube 解算器桥接（按 mtime 优选最新）；
//! 2. 高并发多线程 HTTP Range 206 原位下载（含 403 令牌过期自动刷新直链重试 + 字节 SHA-256 精确一致）；
//! 3. 跨盘多线程 Range 顺序滑动窗口直灌 32MB `MemoryRingBuffer`（乱序到达仍严格保序）；
//! 4. 压缩包安全防线（Zip Slip 拦截、GB18030 中文解码、格式识别）与 ZIP / TAR.GZ 真解析、在线预览与解压闭环。

use crate::archive_ops::{
    archive_default_folder_stem, build_normalized_entries_with_dirs, decode_zip_raw_name,
    detect_archive_format_by_name, extract_tar_to_dir, extract_zip_reader_to_dir,
    inspect_local_tar, inspect_zip_reader, read_local_tar_entry_bytes, read_zip_entry_bytes,
    sanitize_archive_entry_path, ArchiveFormatKind,
};
use crate::cloud_copy_guard::needs_rust_direct_stream_copy;
use crate::fast_transfer::{
    compute_range_plan, download_direct_url_to_local_multi_range, pump_direct_spec_to_ring,
    ResolvedCloudDownloadSpec, MAX_USER_CONCURRENCY, MULTI_RANGE_THRESHOLD_BYTES,
};
use crate::mobile_video_engine::discover_youtube_solver_endpoint;
use crate::paths::AppPaths;
use crate::storage::CloudDriveKind;
use crate::transfer::MemoryRingBuffer;
use futures_util::StreamExt;
use reqwest::header::HeaderMap;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn temp_sandbox_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pc_bug_009_{tag}_{}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).expect("create pc_bug_009 sandbox");
    dir
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn make_deterministic_payload(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut state: u64 = 0x517cc1b727220a95;
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let bytes = state.to_le_bytes();
        let n = chunk.len();
        chunk.copy_from_slice(&bytes[..n]);
    }
    out
}

#[derive(Debug, Clone)]
struct RecordedRangeRequest {
    path: String,
    range_header: Option<String>,
    status: u16,
}

async fn spawn_range_test_server(
    payload: Arc<Vec<u8>>,
    fail_once_with_403_on_path: Option<String>,
    delay_first_chunk_ms: u64,
) -> (
    String,
    Arc<StdMutex<Vec<RecordedRangeRequest>>>,
    Arc<AtomicBool>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback range server");
    let addr = listener.local_addr().expect("local addr");
    let records = Arc::new(StdMutex::new(Vec::<RecordedRangeRequest>::new()));
    let shutdown = Arc::new(AtomicBool::new(false));
    let failed_403_once = Arc::new(AtomicBool::new(false));

    let records_bg = records.clone();
    let shutdown_bg = shutdown.clone();
    let handle = tokio::spawn(async move {
        while !shutdown_bg.load(Ordering::Relaxed) {
            let accept_res = tokio::time::timeout(
                std::time::Duration::from_millis(80),
                listener.accept(),
            )
            .await;
            let Ok(Ok((mut socket, _))) = accept_res else {
                continue;
            };
            let payload_conn = payload.clone();
            let records_conn = records_bg.clone();
            let fail_path = fail_once_with_403_on_path.clone();
            let failed_flag = failed_403_once.clone();

            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 4096];
                let Ok(n) = socket.read(&mut req_buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let req_path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();

                let mut range_val: Option<String> = None;
                for line in req_text.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("range") {
                            range_val = Some(v.trim().to_string());
                        }
                    }
                }

                // 模拟一次 CDN 临时签名 403 失效，校验客户端自动 refresh_spec 恢复
                if let Some(target_fail) = fail_path.as_deref() {
                    if req_path == target_fail
                        && range_val.as_deref().is_some_and(|r| !r.starts_with("bytes=0-"))
                        && !failed_flag.swap(true, Ordering::SeqCst)
                    {
                        records_conn.lock().unwrap().push(RecordedRangeRequest {
                            path: req_path,
                            range_header: range_val,
                            status: 403,
                        });
                        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 7\r\nConnection: close\r\n\r\nexpired";
                        let _ = socket.write_all(resp.as_bytes()).await;
                        return;
                    }
                }

                let total = payload_conn.len() as u64;
                if let Some(ref rh) = range_val {
                    if let Some(spec) = rh.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let start = s_str.parse::<u64>().unwrap_or(0);
                        let end = if e_str.is_empty() {
                            total.saturating_sub(1)
                        } else {
                            e_str
                                .parse::<u64>()
                                .unwrap_or(total.saturating_sub(1))
                                .min(total.saturating_sub(1))
                        };
                        if delay_first_chunk_ms > 0 && start == 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_first_chunk_ms))
                                .await;
                        }
                        if start <= end && (end as usize) < payload_conn.len() {
                            let slice = &payload_conn[start as usize..=end as usize];
                            records_conn.lock().unwrap().push(RecordedRangeRequest {
                                path: req_path,
                                range_header: range_val.clone(),
                                status: 206,
                            });
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                start,
                                end,
                                total,
                                slice.len()
                            );
                            let _ = socket.write_all(header.as_bytes()).await;
                            let _ = socket.write_all(slice).await;
                            return;
                        }
                    }
                }

                records_conn.lock().unwrap().push(RecordedRangeRequest {
                    path: req_path,
                    range_header: range_val,
                    status: 200,
                });
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    payload_conn.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&payload_conn).await;
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), records, shutdown, handle)
}

#[test]
fn android_shared_marker_discovery_bridges_files_and_data_dirs() {
    let app_root = temp_sandbox_dir("android_dirs");
    let rust_data_dir = app_root.join("openlist");
    let kotlin_files_dir = app_root.join("files").join("openlist");
    std::fs::create_dir_all(&rust_data_dir).unwrap();
    std::fs::create_dir_all(&kotlin_files_dir).unwrap();

    let paths = AppPaths {
        release_dir: app_root.clone(),
        bin_dir: app_root.join("bin"),
        data_dir: rust_data_dir.clone(),
        temp_dir: app_root.join("temp"),
        webview_dir: app_root.join("webview2"),
        config_file: rust_data_dir.join("cloudglass_config.json"),
        bridge_config_file: rust_data_dir.join("companion_bridge.json"),
        video_cookies_file: rust_data_dir.join("video_cookies.txt"),
    };

    // 验证候选共享目录同时覆盖 <dataDir>/openlist 与 <dataDir>/files/openlist
    let candidates = paths.android_shared_marker_dirs();
    assert!(candidates.contains(&rust_data_dir));
    assert!(candidates.contains(&kotlin_files_dir));

    // 场景 1：仅 Kotlin 写入 <filesDir>/openlist，Rust <dataDir>/openlist 为空（复现旧版 Android 路径错位）
    let kotlin_bridge_file = kotlin_files_dir.join("android_yt_solver_bridge.json");
    std::fs::write(
        &kotlin_bridge_file,
        r#"{"port":45123,"token":"kotlin-files-token-abc"}"#,
    )
    .unwrap();

    let found_from_files = discover_youtube_solver_endpoint(&paths)
        .expect("must discover solver bridge written in sibling files/openlist");
    assert_eq!(found_from_files.url, "http://127.0.0.1:45123/solve");
    assert_eq!(found_from_files.token, "kotlin-files-token-abc");

    // 场景 2：双写后若 <dataDir>/openlist 更新了更新端口，应按 mtime 优选最新文件
    std::thread::sleep(std::time::Duration::from_millis(35));
    let rust_bridge_file = rust_data_dir.join("android_yt_solver_bridge.json");
    std::fs::write(
        &rust_bridge_file,
        r#"{"port":46999,"token":"newer-data-dir-token-xyz"}"#,
    )
    .unwrap();

    let found_latest = discover_youtube_solver_endpoint(&paths)
        .expect("must prefer newer bridge json");
    assert_eq!(found_latest.url, "http://127.0.0.1:46999/solve");
    assert_eq!(found_latest.token, "newer-data-dir-token-xyz");

    let _ = std::fs::remove_dir_all(&app_root);
}

#[test]
fn fast_transfer_plan_concurrency_cap_and_cloud_to_local_routing() {
    assert_eq!(MAX_USER_CONCURRENCY, 16);
    assert_eq!(MULTI_RANGE_THRESHOLD_BYTES, 4 * 1024 * 1024);

    // 小于 4MB 保持单路零额外连接开销
    let small = compute_range_plan(2 * 1024 * 1024, 8);
    assert_eq!(small.workers, 1);
    assert_eq!(small.total_chunks, 1);

    // 10MB 拆 2MB × 4 路并发
    let mid = compute_range_plan(10 * 1024 * 1024, 8);
    assert_eq!(mid.chunk_size, 2 * 1024 * 1024);
    assert_eq!(mid.workers, 4);
    assert_eq!(mid.total_chunks, 5);

    // 64MB 拆 3MB × 6 路并发
    let large = compute_range_plan(64 * 1024 * 1024, 8);
    assert_eq!(large.chunk_size, 3 * 1024 * 1024);
    assert_eq!(large.workers, 6);

    // 512MB 拆 4MB × 8 路并发
    let huge = compute_range_plan(512 * 1024 * 1024, 8);
    assert_eq!(huge.chunk_size, 4 * 1024 * 1024);
    assert_eq!(huge.workers, 8);

    // 云盘 -> Local 必须走 Rust 多线程 Range 高速直写通道，而同盘 Local -> Local 保持原生快移
    assert!(needs_rust_direct_stream_copy("/aliyun/课程/视频.mp4", "/local/Downloads"));
    assert!(needs_rust_direct_stream_copy("/quark/文档/讲义.pdf", "/local/Docs"));
    assert!(needs_rust_direct_stream_copy("/baidu/资料/大包.zip", "/local/Archives"));
    assert!(!needs_rust_direct_stream_copy("/local/A/1.txt", "/local/B"));
}

#[tokio::test]
async fn multi_range_direct_download_loopback_verifies_206_parallel_and_byte_exact() {
    let payload = Arc::new(make_deterministic_payload(6 * 1024 * 1024 + 321_987));
    let expected_sha = sha256_hex(&payload);
    let (base_url, records, shutdown, server_handle) = spawn_range_test_server(
        payload.clone(),
        Some("/cdn/v1/file.bin".to_string()),
        0,
    )
    .await;

    let sandbox = temp_sandbox_dir("multi_range_dl");
    let target_file = sandbox.join("downloaded_movie.bin");
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let progress_events = Arc::new(AtomicUsize::new(0));

    let initial_spec = ResolvedCloudDownloadSpec {
        url: format!("{base_url}/cdn/v1/file.bin"),
        headers: HeaderMap::new(),
        exact_size: payload.len() as u64,
        is_direct_cdn: true,
        drive_kind: CloudDriveKind::Aliyun,
    };

    let refresh_url = format!("{base_url}/cdn/v2/file.bin");
    let refresh_count_cl = refresh_count.clone();
    let exact_len = payload.len() as u64;
    let progress_events_cl = progress_events.clone();

    let downloaded = download_direct_url_to_local_multi_range(
        initial_spec,
        None,
        &target_file,
        4,
        &cancel_flag,
        move || {
            let url = refresh_url.clone();
            let cnt = refresh_count_cl.clone();
            async move {
                cnt.fetch_add(1, Ordering::SeqCst);
                Ok(ResolvedCloudDownloadSpec {
                    url,
                    headers: HeaderMap::new(),
                    exact_size: exact_len,
                    is_direct_cdn: true,
                    drive_kind: CloudDriveKind::Aliyun,
                })
            }
        },
        move |_p| {
            progress_events_cl.fetch_add(1, Ordering::Relaxed);
        },
    )
    .await
    .expect("multi-range loopback download should succeed");

    shutdown.store(true, Ordering::Relaxed);
    let _ = server_handle.await;

    assert_eq!(downloaded, payload.len() as u64);
    assert!(
        refresh_count.load(Ordering::SeqCst) >= 1,
        "403 签名过期时应自动触发 refresh_spec 刷新直链"
    );
    assert!(
        progress_events.load(Ordering::Relaxed) >= 1,
        "下载过程应回报实时进度事件"
    );

    let reqs = records.lock().unwrap().clone();
    let count_206 = reqs.iter().filter(|r| r.status == 206).count();
    let count_403 = reqs.iter().filter(|r| r.status == 403).count();
    let all_206_have_range = reqs
        .iter()
        .filter(|r| r.status == 206)
        .all(|r| r.range_header.as_deref().is_some_and(|h| h.starts_with("bytes=")));
    let has_v2 = reqs.iter().any(|r| r.path == "/cdn/v2/file.bin" && r.status == 206);
    assert!(
        count_206 >= 4,
        "6.3MB 文件应拆分 >=4 次真实 HTTP 206 Range 请求，实际={count_206}, 流水={reqs:?}"
    );
    assert!(all_206_have_range, "所有 206 响应对应的请求均须携带有效 bytes= Range 头");
    assert_eq!(count_403, 1, "应真实命中并自愈一次 403 失效分片");
    assert!(has_v2, "刷新直链后应切换到新 URL /cdn/v2/file.bin 继续拉取");

    let disk_bytes = std::fs::read(&target_file).expect("read downloaded file");
    assert_eq!(disk_bytes.len(), payload.len());
    assert_eq!(sha256_hex(&disk_bytes), expected_sha);

    // 确认无残留 .cgpart
    let leftover_part = target_file.with_extension("bin.cgpart");
    assert!(!leftover_part.exists(), "完成后不得残留 .cgpart 临时文件");

    let _ = std::fs::remove_dir_all(&sandbox);
}

#[tokio::test]
async fn multi_range_sliding_window_ring_pump_preserves_exact_order() {
    let payload = Arc::new(make_deterministic_payload(6 * 1024 * 1024 + 77_777));
    let expected_sha = sha256_hex(&payload);
    // 刻意延迟首片 25ms，验证并发乱序返回时仍严格按分片顺序推入 MemoryRingBuffer
    let (base_url, records, shutdown, server_handle) =
        spawn_range_test_server(payload.clone(), None, 25).await;

    let ring = MemoryRingBuffer::new(16 * 1024 * 1024);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let spec = ResolvedCloudDownloadSpec {
        url: format!("{base_url}/stream/movie.mkv"),
        headers: HeaderMap::new(),
        exact_size: payload.len() as u64,
        is_direct_cdn: true,
        drive_kind: CloudDriveKind::Quark,
    };

    let mut reader_stream = ring.clone().into_reader_stream();
    let consumer = tokio::spawn(async move {
        let mut collected = Vec::new();
        while let Some(chunk_res) = reader_stream.next().await {
            let chunk = chunk_res.expect("ring stream chunk ok");
            collected.extend_from_slice(&chunk);
        }
        collected
    });

    let refresh_spec = spec.clone();
    let pumped = pump_direct_spec_to_ring(
        spec,
        None,
        &ring,
        4,
        &cancel_flag,
        move || {
            let s = refresh_spec.clone();
            async move { Ok(s) }
        },
        |_p| {},
    )
    .await
    .expect("sliding window ring pump should succeed");
    ring.finish().await;

    let collected = consumer.await.expect("ring consumer join");
    shutdown.store(true, Ordering::Relaxed);
    let _ = server_handle.await;

    assert_eq!(pumped, payload.len() as u64);
    assert_eq!(collected.len(), payload.len());
    assert_eq!(sha256_hex(&collected), expected_sha);

    let reqs = records.lock().unwrap();
    let range_206_count = reqs.iter().filter(|r| r.status == 206).count();
    assert!(
        range_206_count >= 4,
        "跨盘滑窗应真实发出 >=4 次 206 Range 并发请求，实际={range_206_count}"
    );
}

#[test]
fn archive_security_zip_slip_gbk_and_format_detection() {
    // 1. Zip Slip 路径穿越与非法绝对路径拦截
    assert_eq!(sanitize_archive_entry_path("../evil.txt"), None);
    assert_eq!(sanitize_archive_entry_path("a/../../etc/passwd"), None);
    assert_eq!(sanitize_archive_entry_path("/etc/passwd"), None);
    assert_eq!(sanitize_archive_entry_path(r"C:\Windows\System32\cmd.exe"), None);
    assert_eq!(sanitize_archive_entry_path("bad\0name.txt"), None);
    assert_eq!(
        sanitize_archive_entry_path(r".\课程资料\第一章/成人护理学.txt"),
        Some("课程资料/第一章/成人护理学.txt".to_string())
    );

    // 2. UTF-8 与 GB18030 中文文件名解码（防旧版 Windows 压缩包乱码）
    let utf8_name = "临床护理/教学大纲.docx";
    assert_eq!(decode_zip_raw_name(utf8_name.as_bytes()), utf8_name);
    let (gbk_bytes, _, had_err) = encoding_rs::GB18030.encode("成人护理学/第一章讲义.pdf");
    assert!(!had_err);
    assert_eq!(decode_zip_raw_name(&gbk_bytes), "成人护理学/第一章讲义.pdf");

    // 3. 格式识别与默认解压子目录名
    assert_eq!(detect_archive_format_by_name("资料.ZIP").unwrap(), ArchiveFormatKind::Zip);
    assert_eq!(detect_archive_format_by_name("backup.tar.gz").unwrap(), ArchiveFormatKind::TarGz);
    assert_eq!(detect_archive_format_by_name("pack.tgz").unwrap(), ArchiveFormatKind::TarGz);
    assert_eq!(detect_archive_format_by_name("bundle.7z").unwrap(), ArchiveFormatKind::SevenZ);
    let rar_err = detect_archive_format_by_name("old.rar").unwrap_err();
    assert!(rar_err.contains("RAR"));

    assert_eq!(archive_default_folder_stem("课程合集.tar.gz"), "课程合集");
    assert_eq!(archive_default_folder_stem("成人护理学.zip"), "成人护理学");
}

#[test]
fn archive_zip_and_targz_inspect_preview_and_extract_roundtrip() {
    // 1. 构建真实 ZIP：含 UTF-8 中文文件、嵌套子目录、二进制数据 + 恶意 Zip Slip 条目
    let mut zip_buf = Cursor::new(Vec::<u8>::new());
    {
        let mut writer = zip::ZipWriter::new(&mut zip_buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        writer.start_file("课程/第一章/大纲.txt", opts).unwrap();
        writer
            .write_all("成人护理学核心大纲：循环系统与呼吸系统护理".as_bytes())
            .unwrap();

        writer.start_file("课程/封面.png", opts).unwrap();
        let png_sig: [u8; 16] = [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R',
        ];
        writer.write_all(&png_sig).unwrap();

        writer.start_file("../escape_attack.sh", opts).unwrap();
        writer.write_all(b"rm -rf /").unwrap();

        writer.finish().unwrap();
    }
    let zip_bytes = zip_buf.into_inner();

    // 校验目录解析与隐式目录补齐 + Zip Slip 过滤
    let raw_entries = inspect_zip_reader(Cursor::new(&zip_bytes)).expect("inspect zip");
    let (entries, total_files, total_dirs, total_uncompressed, has_encrypted) =
        build_normalized_entries_with_dirs(raw_entries);
    assert_eq!(total_files, 2, "恶意 Zip Slip 条目必须被剔除，仅保留 2 个合法文件");
    assert_eq!(total_dirs, 2, "应自动补齐 课程 与 课程/第一章 两个目录节点");
    assert!(!has_encrypted);
    assert!(total_uncompressed > 40);
    assert!(
        entries.iter().all(|e| !e.path.contains("escape_attack")),
        "条目清单严禁包含路径穿越文件"
    );

    // 校验单文件在线预览字节精确还原
    let (preview_bytes, full_size, truncated) =
        read_zip_entry_bytes(Cursor::new(&zip_bytes), "课程/第一章/大纲.txt", None, 1024 * 1024)
            .expect("preview zip text entry");
    assert!(!truncated);
    assert_eq!(full_size as usize, preview_bytes.len());
    assert_eq!(
        String::from_utf8(preview_bytes).unwrap(),
        "成人护理学核心大纲：循环系统与呼吸系统护理"
    );

    // 校验按勾选子集解压与全量解压
    let sandbox = temp_sandbox_dir("archive_extract");
    let mut selected = HashSet::new();
    selected.insert("课程/封面.png".to_string());
    let subset = extract_zip_reader_to_dir(
        Cursor::new(&zip_bytes),
        &Some(selected),
        None,
        &sandbox,
    )
    .expect("extract selected zip entry");
    assert_eq!(subset.len(), 1);
    assert_eq!(subset[0].0, "课程/封面.png");
    assert_eq!(std::fs::read(&subset[0].1).unwrap()[..4], [0x89, b'P', b'N', b'G']);

    let all_out = extract_zip_reader_to_dir(Cursor::new(&zip_bytes), &None, None, &sandbox)
        .expect("extract all zip entries");
    assert_eq!(all_out.len(), 2);

    // 2. 构建真实 .tar.gz 并验证解析、单文件预览与落盘解压
    let tgz_path = sandbox.join("sample.tar.gz");
    {
        let file = std::fs::File::create(&tgz_path).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar_builder = tar::Builder::new(enc);

        let content = "PureCloud TAR.GZ 压缩包在线解析实测通过！".as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar_builder
            .append_data(&mut header, "notes/readme.txt", content)
            .unwrap();
        let enc = tar_builder.into_inner().unwrap();
        enc.finish().unwrap();
    }

    let tar_entries = inspect_local_tar(&tgz_path, true).expect("inspect tar.gz");
    assert_eq!(tar_entries.len(), 1);
    assert_eq!(tar_entries[0].path, "notes/readme.txt");

    let (tar_preview, tar_full, tar_trunc) =
        read_local_tar_entry_bytes(&tgz_path, true, "notes/readme.txt", 4096)
            .expect("preview tar.gz entry");
    assert!(!tar_trunc);
    assert_eq!(tar_full as usize, tar_preview.len());
    assert_eq!(
        String::from_utf8(tar_preview).unwrap(),
        "PureCloud TAR.GZ 压缩包在线解析实测通过！"
    );

    let tar_extract_dir = sandbox.join("tar_out");
    std::fs::create_dir_all(&tar_extract_dir).unwrap();
    let tar_extracted = extract_tar_to_dir(&tgz_path, true, &None, &tar_extract_dir)
        .expect("extract tar.gz");
    assert_eq!(tar_extracted.len(), 1);
    assert_eq!(
        String::from_utf8(std::fs::read(&tar_extracted[0].1).unwrap()).unwrap(),
        "PureCloud TAR.GZ 压缩包在线解析实测通过！"
    );

    let _ = std::fs::remove_dir_all(&sandbox);
}
