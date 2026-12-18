use crate::archive_ops::{extract_zip_reader_to_dir, inspect_zip_reader};
use crate::fast_transfer::{
    download_direct_url_to_local_multi_range, pump_direct_spec_to_ring, ResolvedCloudDownloadSpec,
};
use crate::storage::CloudDriveKind;
use crate::transfer::MemoryRingBuffer;
use futures_util::StreamExt;
use reqwest::header::HeaderMap;
use std::io::{Cursor, Write};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

async fn serve_full_response(
    payload: Vec<u8>,
    before_rest: Option<oneshot::Receiver<()>>,
) -> (ResolvedCloudDownloadSpec, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let size = payload.len() as u64;
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut request = String::new();
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).await.unwrap();
            if read == 0 || line == "\r\n" {
                break;
            }
            request.push_str(&line);
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        let first = payload.len().min(64 * 1024);
        let _ = socket.write_all(&payload[..first]).await;
        if let Some(wait) = before_rest {
            wait.await.unwrap();
        }
        let _ = socket.write_all(&payload[first..]).await;
        request
    });
    let spec = ResolvedCloudDownloadSpec {
        url,
        headers: HeaderMap::new(),
        exact_size: size,
        is_direct_cdn: false,
        drive_kind: CloudDriveKind::Local,
    };
    (spec, task)
}

#[tokio::test]
async fn full_response_starts_pumping_before_the_source_finishes() {
    let payload: Vec<u8> = (0..5 * 1024 * 1024).map(|n| (n % 251) as u8).collect();
    let (release, before_rest) = oneshot::channel();
    let (spec, source) = serve_full_response(payload.clone(), Some(before_rest)).await;
    let ring = MemoryRingBuffer::new(1024 * 1024);
    let mut reader = ring.clone().into_reader_stream();
    let writer = tokio::spawn(async move {
        let result = pump_direct_spec_to_ring(
            spec,
            None,
            &ring,
            4,
            &Arc::new(AtomicBool::new(false)),
            || async { Err("不应刷新公开测试地址".to_string()) },
            |_| {},
        )
        .await;
        ring.finish().await;
        result
    });

    let early = tokio::time::timeout(Duration::from_secs(2), reader.next()).await;
    release.send(()).unwrap();
    let mut received = Vec::new();
    let streamed_early = if let Ok(Some(chunk)) = early {
        received.extend_from_slice(&chunk.unwrap());
        true
    } else {
        false
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(chunk) = reader.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
    })
    .await
    .unwrap();
    let request = source.await.unwrap();
    assert!(request.starts_with("GET /file "));
    assert!(request.to_ascii_lowercase().contains("range: bytes=0-"));
    assert_eq!(writer.await.unwrap().unwrap(), payload.len() as u64);
    assert!(received == payload, "整包响应回落必须逐字节传输");
    assert!(streamed_early, "源端尚未返回全部数据时，目的端就应收到数据");
}

#[tokio::test]
async fn local_download_preserves_existing_file_if_source_size_changes() {
    let base = std::env::temp_dir().join(format!("pc-bug-010-{:016x}", rand::random::<u64>()));
    tokio::fs::create_dir(&base).await.unwrap();
    let target = base.join("file.txt");
    tokio::fs::write(&target, b"older").await.unwrap();
    let (mut spec, source) = serve_full_response(b"new".to_vec(), None).await;
    spec.exact_size = 5;
    let result = download_direct_url_to_local_multi_range(
        spec,
        None,
        &target,
        4,
        &Arc::new(AtomicBool::new(false)),
        || async { Err("不应刷新公开测试地址".to_string()) },
        |_| {},
    )
    .await;
    let request = source.await.unwrap();
    let after = tokio::fs::read(&target).await.unwrap();
    let mut entries = tokio::fs::read_dir(&base).await.unwrap();
    assert!(entries.next_entry().await.unwrap().is_some());
    assert!(entries.next_entry().await.unwrap().is_none());
    drop(entries);
    std::fs::remove_dir_all(&base).unwrap();
    assert!(request.starts_with("GET /file "));
    assert!(result.is_err(), "源文件字节数与元数据不同时必须失败");
    assert_eq!(&after, b"older");
}

#[test]
fn zip_entry_limit_never_reports_a_partial_archive_as_success() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("first.txt", options).unwrap();
    zip.write_all(b"first").unwrap();
    for index in 1..20_000 {
        zip.add_directory(format!("folder_{index}/"), options)
            .unwrap();
    }
    zip.start_file("last.txt", options).unwrap();
    zip.write_all(b"last").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let dir = std::env::temp_dir().join(format!("pc-bug-010-{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&dir).unwrap();
    let listed = inspect_zip_reader(Cursor::new(&bytes));
    let extracted = extract_zip_reader_to_dir(Cursor::new(&bytes), &None, None, &dir);
    let placed_files = std::fs::read_dir(&dir).unwrap().count();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(listed.is_err(), "超出条目上限应给出明确提示");
    assert!(extracted.is_err(), "全部解压不得截断后显示成功");
    assert_eq!(placed_files, 0, "超出条目上限应在写文件前退出");
}

#[tokio::test]
async fn same_path_and_size_reads_the_replaced_archive_and_cleans_temporary_files() {
    use crate::archive_ops::preview_cloud_archive_entry;
    use crate::config::{CloudGlassConfig, ProxyMode};
    use crate::media_gateway::MediaGateway;
    use crate::openlist::OpenListManager;
    use crate::paths::AppPaths;
    use crate::proxy::resolve_effective_proxy;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;
    use tokio::sync::Mutex;

    fn tar_with_text(contents: &[u8]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "readme.txt", contents)
            .unwrap();
        tar.into_inner().unwrap()
    }

    let old = tar_with_text(b"version A");
    let new = tar_with_text(b"version B");
    assert_eq!(old.len(), new.len());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let revision = Arc::new(AtomicUsize::new(0));
    let remote_revision = revision.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut input = BufReader::new(&mut socket);
            let mut first = String::new();
            input.read_line(&mut first).await.unwrap();
            let mut length = 0usize;
            let mut authorization = String::new();
            loop {
                let mut line = String::new();
                if input.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    } else if name.eq_ignore_ascii_case("authorization") {
                        authorization = value.trim().to_string();
                    }
                }
            }
            let mut payload = vec![0; length];
            input.read_exact(&mut payload).await.unwrap();

            let (status, body) = if first.starts_with("GET /api/public/settings ") {
                (
                    200,
                    br#"{"code":200,"data":{"version":"fixture"}}"#.to_vec(),
                )
            } else if first.starts_with("GET /api/public/init_status ") {
                (200, br#"{"code":200,"data":{"initialized":true}}"#.to_vec())
            } else if first.starts_with("GET /api/admin/storage/list ")
                && authorization == "fixture-session"
            {
                (200, br#"{"code":200,"data":{"content":[]}}"#.to_vec())
            } else if first.starts_with("POST /api/fs/get ") && authorization == "fixture-session" {
                let data = serde_json::json!({
                    "code": 200,
                    "data": {"size": old.len(), "raw_url": format!("http://{address}/archive.tar")}
                });
                (200, serde_json::to_vec(&data).unwrap())
            } else if first.starts_with("GET /archive.tar ") {
                let tar = if remote_revision.load(Ordering::Acquire) == 0 {
                    &old
                } else {
                    &new
                };
                (200, tar.clone())
            } else {
                (404, Vec::new())
            };
            recorded
                .lock()
                .await
                .push((first, status, payload, body.len()));
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let headers = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
        }
    });

    let root = std::env::temp_dir().join(format!("pc-bug-010-{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let paths = AppPaths {
        data_dir: root.clone(),
        bin_dir: root.join("bin"),
        temp_dir: root.join("temp"),
        webview_dir: root.join("webview"),
        config_file: root.join("test_config.json"),
        bridge_config_file: root.join("test_bridge.json"),
        video_cookies_file: root.join("test_cookies.txt"),
        release_dir: root.clone(),
    };
    let config = CloudGlassConfig {
        proxy_mode: ProxyMode::Direct,
        preferred_port: address.port(),
        cached_admin_token: "fixture-session".to_string(),
        ..CloudGlassConfig::default()
    };
    let proxy = resolve_effective_proxy(&config);
    let mut engine = OpenListManager::new(paths, config, proxy);
    assert!(engine.probe_and_sync_health().await);
    let engine = Arc::new(Mutex::new(engine));
    let gateway = MediaGateway::start(engine.clone()).await.unwrap();
    let first = preview_cloud_archive_entry(
        &engine,
        &gateway,
        "/local/archive.tar",
        "readme.txt",
        None,
        1,
        false,
    )
    .await;
    revision.store(1, Ordering::Release);
    let second = preview_cloud_archive_entry(
        &engine,
        &gateway,
        "/local/archive.tar",
        "readme.txt",
        None,
        1,
        false,
    )
    .await;
    let cached = std::fs::read_dir(root.join("temp/archive_cache"))
        .unwrap()
        .count();
    server.abort();
    let _ = server.await;
    drop(gateway);
    drop(engine);
    let observed = requests.lock().await;
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(first.unwrap().text_content.as_deref(), Some("version A"));
    assert_eq!(second.unwrap().text_content.as_deref(), Some("version B"));
    let gets: Vec<_> = observed
        .iter()
        .filter(|row| row.0.starts_with("GET /archive.tar "))
        .collect();
    assert_eq!(gets.len(), 2);
    assert!(gets.iter().all(|row| row.1 == 200 && row.3 > 0));
    let lookups: Vec<_> = observed
        .iter()
        .filter(|row| row.0.starts_with("POST /api/fs/get "))
        .collect();
    assert_eq!(lookups.len(), 2);
    for (_, status, body, _) in lookups {
        assert_eq!(*status, 200);
        let args: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(args["path"], "/local/archive.tar");
    }
    assert_eq!(cached, 0, "预览完成后应清理本次下载的压缩包");
}
