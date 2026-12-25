use crate::config::CloudGlassConfig;
use crate::db_guard::{
    backup_healthy_db, heal_db_before_openlist_spawn, inspect_openlist_db, mark_intentional_empty,
    DbHealOutcome, DbInspection,
};
use crate::hls_mp4_index::{duration_micros, patch_fmp4_init_duration};
use crate::media_gateway::{extract_quark_api_duration_sec, probe_remote_media_duration};
use crate::sync_vault::{
    detect_primary_lan_ip, encrypt_vault_with_raw_key, import_from_sync_code_with_options,
    is_fake_tun_ipv4, parse_short_sync_input, rank_lan_ipv4_candidates, LanSyncStartOptions,
    PortableDriveRecord, SyncCoordinator, SyncImportOptions, SyncVaultPayload,
    SyncedAppPreferences,
};
use crate::ts_to_mp4::{
    probe_media_duration_from_head_tail, remux_ts_file_to_faststart_mp4, RemuxOutcome,
};
use crate::video_captions::{
    download_caption_tracks, merge_youtube_caption_tracks, youtube_caption_tracks,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pc_bug_016_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn seed_openlist_db(db_path: &std::path::Path, mounts: &[(&str, &str)]) {
    let conn = Connection::open(db_path).expect("open sqlite");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS x_storages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            mount_path TEXT,
            driver TEXT,
            disabled INTEGER DEFAULT 0,
            status TEXT DEFAULT 'work',
            addition TEXT DEFAULT '{}'
        );
        DELETE FROM x_storages;",
    )
    .expect("init x_storages");
    for (mp, drv) in mounts {
        conn.execute(
            "INSERT INTO x_storages (mount_path, driver, disabled, status) VALUES (?1, ?2, 0, 'work')",
            rusqlite::params![mp, drv],
        )
        .expect("insert storage");
    }
}

#[test]
fn test_pc_bug_016_db_guard_backup_and_self_heal_corrupt_or_empty() {
    let data_dir = unique_temp_dir("db_guard");
    let db_path = data_dir.join("data.db");

    seed_openlist_db(
        &db_path,
        &[
            ("/aliyun", "AliyundriveOpen"),
            ("/quark", "Quark"),
            ("/gdrive", "GoogleDrive"),
            ("/local/C盘", "Local"),
        ],
    );
    assert_eq!(
        inspect_openlist_db(&db_path),
        DbInspection::Healthy { storage_count: 4 }
    );

    let snap = backup_healthy_db(&data_dir)
        .expect("backup healthy db")
        .expect("backup path returned");
    assert!(snap.is_file());

    // 1. 模拟异常重启把 data.db 重建为 0 条挂载的空库：绝不用 0 条覆盖健康备份，并自动自愈恢复 4 个挂载！
    seed_openlist_db(&db_path, &[]);
    assert_eq!(inspect_openlist_db(&db_path), DbInspection::EmptyValid);
    assert!(
        backup_healthy_db(&data_dir).expect("skip empty backup").is_none(),
        "0 条挂载空库绝不能覆盖历史健康快照"
    );

    let heal_empty = heal_db_before_openlist_spawn(&data_dir);
    assert!(matches!(
        heal_empty,
        DbHealOutcome::Restored {
            storage_count: 4,
            ..
        }
    ));
    assert_eq!(
        inspect_openlist_db(&db_path),
        DbInspection::Healthy { storage_count: 4 }
    );

    // 2. 模拟 data.db 文件彻底损坏：自动隔离损坏文件为 data.db.corrupt.* 并恢复 4 个挂载
    std::fs::write(&db_path, b"corrupted_non_sqlite_bytes_1234567890").expect("corrupt db");
    std::fs::write(data_dir.join("data.db-wal"), b"fixture transaction log").unwrap();
    assert!(matches!(
        inspect_openlist_db(&db_path),
        DbInspection::Corrupt(_)
    ));
    let heal_corrupt = heal_db_before_openlist_spawn(&data_dir);
    assert!(matches!(
        heal_corrupt,
        DbHealOutcome::Restored {
            storage_count: 4,
            ..
        }
    ));
    assert_eq!(
        inspect_openlist_db(&db_path),
        DbInspection::Healthy { storage_count: 4 }
    );
    let has_quarantine = std::fs::read_dir(&data_dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("data.db.corrupt."));
    assert!(has_quarantine, "损坏的原库应被隔离留存而非直接丢弃");
    assert!(std::fs::read_dir(&data_dir).unwrap().flatten().any(|entry| {
        std::fs::read(entry.path().join("data.db-wal"))
            .is_ok_and(|bytes| bytes == b"fixture transaction log")
    }));

    // 3. 模拟用户主动卸载全部网盘并落盘确认标记：重启时尊重用户意图不误恢复
    seed_openlist_db(&db_path, &[]);
    mark_intentional_empty(&data_dir).unwrap();
    assert_eq!(
        heal_db_before_openlist_spawn(&data_dir),
        DbHealOutcome::IntentionalEmpty
    );

    let _ = std::fs::remove_dir_all(&data_dir);
}

#[test]
fn test_pc_bug_017_db_respects_write_lock_and_intentional_removal() {
    let dir = unique_temp_dir("db_locked");
    let db = dir.join("data.db");
    seed_openlist_db(&db, &[("/old", "Local")]);
    backup_healthy_db(&dir).unwrap().unwrap();
    let writer = Connection::open(&db).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    assert!(matches!(inspect_openlist_db(&db), DbInspection::Unavailable(_)));
    assert!(matches!(heal_db_before_openlist_spawn(&dir), DbHealOutcome::Deferred(_)));
    assert!(db.is_file());
    writer.execute_batch("ROLLBACK; DELETE FROM x_storages;").unwrap();
    drop(writer);
    mark_intentional_empty(&dir).unwrap();
    std::fs::rename(&db, dir.join("empty.db")).unwrap();
    assert_eq!(
        heal_db_before_openlist_spawn(&dir),
        DbHealOutcome::IntentionalEmpty
    );
    assert!(!db.exists());
    seed_openlist_db(&db, &[("/new", "Local")]);
    backup_healthy_db(&dir).unwrap().unwrap();
    std::fs::remove_file(&db).unwrap();
    assert!(matches!(heal_db_before_openlist_spawn(&dir), DbHealOutcome::Restored { storage_count: 1, .. }));
    assert_eq!(Connection::open(&db).unwrap()
        .query_row::<String, _, _>("SELECT mount_path FROM x_storages", [], |row| row.get(0))
        .unwrap(), "/new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_pc_bug_016_lan_ip_ranking_filters_fake_tun_and_virtual_adapters() {
    let ranked = rank_lan_ipv4_candidates(vec![
        ("NexGen TUN".to_string(), Ipv4Addr::new(198, 18, 0, 1)),
        ("Mihomo Meta".to_string(), Ipv4Addr::new(198, 19, 10, 2)),
        (
            "vEthernet (WSL (Hyper-V firewall))".to_string(),
            Ipv4Addr::new(172, 27, 96, 1),
        ),
        (
            "以太网 2 (APIPA)".to_string(),
            Ipv4Addr::new(169, 254, 18, 9),
        ),
        ("Tailscale".to_string(), Ipv4Addr::new(100, 97, 32, 24)),
        (
            "无线局域网适配器 WLAN 2".to_string(),
            Ipv4Addr::new(172, 20, 10, 7),
        ),
    ]);

    assert_eq!(
        ranked,
        vec!["172.20.10.7".to_string(), "100.97.32.24".to_string()]
    );

    // 验证当前宿主机真实探测绝不再返回 198.18.0.0/15 TUN 假地址
    let live_primary = detect_primary_lan_ip();
    if let Ok(ip) = live_primary.parse::<Ipv4Addr>() {
        assert!(
            !is_fake_tun_ipv4(ip),
            "宿主机首选同步 IP 绝不能为 TUN 假地址，实际返回: {live_primary}"
        );
    }

    // 验证 6 位短码解析兼容多种输入格式
    assert_eq!(
        parse_short_sync_input("482-916"),
        Some(("482916".to_string(), None))
    );
    assert_eq!(
        parse_short_sync_input(" 482 916 "),
        Some(("482916".to_string(), None))
    );
    assert_eq!(
        parse_short_sync_input("482916@172.20.10.7:51234"),
        Some((
            "482916".to_string(),
            Some("172.20.10.7:51234".to_string())
        ))
    );
    assert_eq!(parse_short_sync_input("CGV2.abc#k=xyz"), None);
}

#[derive(Default)]
struct MockOpenListState {
    storages: Vec<Value>,
    requests: Vec<String>,
}

async fn spawn_mock_openlist_server(initial_storages: Vec<Value>) -> (String, Arc<Mutex<MockOpenListState>>) {
    let state = Arc::new(Mutex::new(MockOpenListState {
        storages: initial_storages,
        requests: Vec::new(),
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock openlist");
    let port = listener.local_addr().unwrap().port();
    let st_clone = state.clone();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = st_clone.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                let mut header_end = 0usize;
                loop {
                    let n = match tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        stream.read(&mut tmp),
                    )
                    .await
                    {
                        Ok(Ok(n)) if n > 0 => n,
                        _ => break,
                    };
                    raw.extend_from_slice(&tmp[..n]);
                    if expected_total.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            let head_str = String::from_utf8_lossy(&raw[..pos]);
                            let cl = head_str
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            expected_total = Some(header_end + cl);
                        }
                    }
                    if let Some(tot) = expected_total {
                        if raw.len() >= tot {
                            break;
                        }
                    }
                }
                if raw.is_empty() {
                    return;
                }
                let head_str = String::from_utf8_lossy(&raw[..header_end.min(raw.len())]);
                let first_line = head_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
                let body_bytes = if header_end <= raw.len() {
                    &raw[header_end..]
                } else {
                    &[]
                };

                let resp_json = {
                    let mut guard = st.lock().unwrap();
                    guard.requests.push(format!("{method} {path}"));
                    match (method, path) {
                        ("GET", "/api/admin/storage/list") => json!({
                            "code": 200,
                            "message": "success",
                            "data": { "content": guard.storages.clone(), "total": guard.storages.len() }
                        }),
                        ("POST", "/api/admin/storage/create") => {
                            if let Ok(mut item) = serde_json::from_slice::<Value>(body_bytes) {
                                let next_id = (guard.storages.len() as i64) + 1;
                                if let Some(obj) = item.as_object_mut() {
                                    obj.insert("id".to_string(), json!(next_id));
                                    obj.insert("status".to_string(), json!("work"));
                                }
                                guard.storages.push(item);
                            }
                            json!({"code": 200, "message": "success", "data": {"id": 1}})
                        }
                        ("POST", "/api/admin/storage/update") => {
                            if let Ok(item) = serde_json::from_slice::<Value>(body_bytes) {
                                if let Some(mp) = item.get("mount_path").and_then(|v| v.as_str()) {
                                    if let Some(slot) = guard.storages.iter_mut().find(|s| {
                                        s.get("mount_path").and_then(|v| v.as_str()) == Some(mp)
                                    }) {
                                        *slot = item;
                                    }
                                }
                            }
                            json!({"code": 200, "message": "success"})
                        }
                        _ => json!({"code": 404, "message": "not found"}),
                    }
                };

                let body_str = resp_json.to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = stream.write_all(http_resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), state)
}

#[tokio::test]
async fn test_pc_bug_016_short_6digit_udp_sync_and_compact_offline_code_e2e() {
    let sender_dir = unique_temp_dir("sync_sender");
    let receiver_dir = unique_temp_dir("sync_receiver");

    // 模拟真实场景中 16KB 体积的 video_cookies.txt，验证精简压缩离线码大幅缩短
    let mut big_cookies = String::from("# Netscape HTTP Cookie File\n");
    for i in 0..160 {
        big_cookies.push_str(&format!(
            ".youtube.com\tTRUE\t/\tTRUE\t1999999999\tCOOKIE_{i:03}\tval_{i:03}_abcdefghijklmnopqrstuvwxyz0123456789\n"
        ));
    }
    std::fs::write(sender_dir.join("video_cookies.txt"), &big_cookies).unwrap();

    let (sender_ol_url, _) = spawn_mock_openlist_server(vec![
        json!({
            "id": 1,
            "mount_path": "/aliyun",
            "driver": "AliyundriveOpen",
            "order": 1,
            "remark": "阿里云盘",
            "cache_expiration": 30,
            "web_proxy": false,
            "webdav_policy": "302_redirect",
            "addition": "{\"refresh_token\":\"rt_demo_aliyun\"}",
            "disabled": false,
            "enable_sign": true,
            "status": "work"
        }),
        json!({
            "id": 2,
            "mount_path": "/quark",
            "driver": "Quark",
            "order": 2,
            "remark": "夸克网盘",
            "cache_expiration": 30,
            "web_proxy": false,
            "webdav_policy": "302_redirect",
            "addition": "{\"cookie\":\"__pus=demo_quark_cookie\"}",
            "disabled": false,
            "enable_sign": true,
            "status": "work"
        }),
    ])
    .await;

    let (receiver_ol_url, receiver_state) = spawn_mock_openlist_server(Vec::new()).await;

    // 挑选独立 UDP 端口避免与本机运行实例冲突
    let temp_udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("alloc udp port");
    let test_udp_port = temp_udp.local_addr().unwrap().port();
    drop(temp_udp);

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut coord = SyncCoordinator::new();
    let prefs = SyncedAppPreferences::from_config(&CloudGlassConfig::default());
    let session = coord
        .start_lan_qr_session_with_options(
            &http,
            &sender_ol_url,
            "mock-token",
            LanSyncStartOptions {
                override_host: Some("127.0.0.1"),
                data_dir: Some(&sender_dir),
                synced_preferences: Some(prefs.clone()),
                discovery_port: Some(test_udp_port),
            },
        )
        .await
        .expect("start lan sync session");

    // 1. 验证 6 位短码格式及离线码压缩瘦身效果
    assert_eq!(session.short_code.len(), 6);
    assert!(session.short_code.chars().all(|c| c.is_ascii_digit()));
    assert!(session.offline_code.starts_with("CGV2."));
    assert!(session.offline_code_full.starts_with("CGV2."));

    // 对比旧版未压缩全量 CGVAULT1 长度：精简压缩码应缩减至少 80%！
    let legacy_payload = SyncVaultPayload {
        version: 2,
        exported_at: "2026-12-10T12:00:00Z".to_string(),
        source_os: "windows".to_string(),
        drives: vec![
            PortableDriveRecord {
                mount_path: "/aliyun".to_string(),
                driver: "AliyundriveOpen".to_string(),
                order: 1,
                remark: "阿里云盘".to_string(),
                cache_expiration: 30,
                web_proxy: false,
                webdav_policy: "302_redirect".to_string(),
                addition: "{\"refresh_token\":\"rt_demo_aliyun\"}".to_string(),
                disabled: false,
                enable_sign: true,
            },
            PortableDriveRecord {
                mount_path: "/quark".to_string(),
                driver: "Quark".to_string(),
                order: 2,
                remark: "夸克网盘".to_string(),
                cache_expiration: 30,
                web_proxy: false,
                webdav_policy: "302_redirect".to_string(),
                addition: "{\"cookie\":\"__pus=demo_quark_cookie\"}".to_string(),
                disabled: false,
                enable_sign: true,
            },
        ],
        video_cookies_raw: Some(big_cookies),
        baidu_cookie_raw: None,
        synced_preferences: Some(prefs),
        sync_root: None,
        computer_access: None,
    };
    let legacy_blob = encrypt_vault_with_raw_key(&legacy_payload, &[7u8; 32]).unwrap();
    assert!(
        session.offline_code.len() * 5 < legacy_blob.len(),
        "精简压缩离线码 ({}) 应比旧版未压缩码 ({}) 缩短至少 80%",
        session.offline_code.len(),
        legacy_blob.len()
    );
    assert!(
        session.offline_code_full.len() < legacy_blob.len() / 2,
        "完整压缩离线码 ({}) 也应比旧版 ({}) 缩短一半以上",
        session.offline_code_full.len(),
        legacy_blob.len()
    );

    // 发送端返回时 UDP 已绑定，接收端可立即发现并配对。
    assert!(session.discovery_available);
    let formatted_short = format!("{}-{}", &session.short_code[..3], &session.short_code[3..]);
    let report = import_from_sync_code_with_options(
        &http,
        &receiver_ol_url,
        "mock-token",
        &formatted_short,
        SyncImportOptions {
            host_hint: None,
            discovery_port: test_udp_port,
            local_sender_port: None,
            data_dir: &receiver_dir,
            gdrive_reachable: true,
        },
    )
    .await
    .expect("6-digit short code auto discovery import must succeed");

    assert_eq!(report.imported_count, 2);
    assert_eq!(report.drive_paths, vec!["/aliyun", "/quark"]);
    assert!(report.synced_cookie_count >= 100);
    assert!(report.preferences_synced);
    assert_eq!(coord.current_status().unwrap().pulled_count, 1);

    {
        let st = receiver_state.lock().unwrap();
        assert_eq!(st.storages.len(), 2);
        assert!(
            st.requests
                .iter()
                .filter(|r| r.as_str() == "POST /api/admin/storage/create")
                .count()
                == 2
        );
    }

    // 3. 验证错误码被配对层拒绝，并且没有发送配置或触碰 OpenList。
    let wrong_code = if session.short_code == "111111" {
        "222222"
    } else {
        "111111"
    };
    let request_count = receiver_state.lock().unwrap().requests.len();
    let wrong_res = import_from_sync_code_with_options(
        &http,
        &receiver_ol_url,
        "mock-token",
        wrong_code,
        SyncImportOptions {
            host_hint: Some(&format!("127.0.0.1:{}", session.port)),
            discovery_port: test_udp_port,
            local_sender_port: None,
            data_dir: &receiver_dir,
            gdrive_reachable: true,
        },
    )
    .await;
    assert!(wrong_res.unwrap_err().contains("同步码不匹配"));
    assert_eq!(coord.current_status().unwrap().pulled_count, 1);
    assert_eq!(receiver_state.lock().unwrap().requests.len(), request_count);

    let legacy_response = http
        .get(format!("http://127.0.0.1:{}/cg-sync/short/legacy", session.port))
        .send().await.unwrap();
    assert_eq!(legacy_response.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(legacy_response.text().await.unwrap(), "Not Found");

    // 4. 验证混入换行的精简压缩离线码也能无损导入
    let multiline_offline = format!(
        "{}\r\n  {}\n",
        &session.offline_code[..32],
        &session.offline_code[32..]
    );
    let offline_report = import_from_sync_code_with_options(
        &http,
        &receiver_ol_url,
        "mock-token",
        &multiline_offline,
        SyncImportOptions {
            host_hint: None,
            discovery_port: test_udp_port,
            local_sender_port: None,
            data_dir: &receiver_dir,
            gdrive_reachable: true,
        },
    )
    .await
    .expect("multiline CGV2 offline code import must succeed");
    assert_eq!(offline_report.imported_count, 2);

    coord.stop_session();
    let _ = std::fs::remove_dir_all(&sender_dir);
    let _ = std::fs::remove_dir_all(&receiver_dir);
}

#[tokio::test]
async fn test_pc_bug_017_busy_discovery_port_supports_verified_direct_import() {
    let dir = unique_temp_dir("manual_sync");
    let occupied = tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let discovery_port = occupied.local_addr().unwrap().port();
    let (sender_url, _) = spawn_mock_openlist_server(vec![json!({
        "id": 1, "mount_path": "/fixture", "driver": "Quark",
        "addition": "{\"fixture\":\"direct-sync\"}", "disabled": false, "status": "work"
    })]).await;
    let (receiver_url, state) = spawn_mock_openlist_server(Vec::new()).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut coord = SyncCoordinator::new();
    let session = coord.start_lan_qr_session_with_options(
        &http, &sender_url, "mock-token", LanSyncStartOptions {
            override_host: Some("127.0.0.1"),
            discovery_port: Some(discovery_port),
            ..LanSyncStartOptions::default()
        },
    ).await.unwrap();
    assert!(!session.discovery_available);
    let addr = format!("127.0.0.1:{}", session.port);
    let imported = import_from_sync_code_with_options(
        &http, &receiver_url, "mock-token", &session.short_code,
        SyncImportOptions {
            host_hint: Some(&addr),
            discovery_port,
            local_sender_port: None,
            data_dir: &dir,
            gdrive_reachable: true,
        },
    ).await.unwrap();
    assert_eq!(imported.drive_paths, vec!["/fixture"]);
    {
        let state = state.lock().unwrap();
        assert!(state.requests.iter().any(|req| req == "POST /api/admin/storage/create"));
        assert_eq!(state.storages.len(), 1);
        assert_eq!(state.storages[0]["addition"], "{\"fixture\":\"direct-sync\"}");
    }
    coord.stop_session();
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(windows)]
#[tokio::test]
async fn test_pc_bug_017_recover_only_missing_enabled_local_mounts() {
    let dir = unique_temp_dir("partial_locals");
    let entry = |name: &str, enabled| crate::config::LocalMountEntry {
        name: name.to_string(),
        mount_path: format!("/local/{name}"),
        local_path: dir.to_string_lossy().into_owned(),
        enabled,
    };
    let entries = [
        entry("present", true),
        entry("missing", true),
        entry("disabled", false),
    ];
    let (url, state) = spawn_mock_openlist_server(vec![json!({
        "id": 1, "mount_path": "/local/present",
        "driver": "Local", "remark": "original", "disabled": true, "status": "disabled"
    })]).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(
        crate::device_bridge::recover_missing_local_mounts(&http, &url, "mock-token", &entries)
            .await.unwrap(),
        1
    );
    assert_eq!(
        crate::device_bridge::recover_missing_local_mounts(&http, &url, "mock-token", &entries)
            .await.unwrap(),
        0
    );
    {
        let state = state.lock().unwrap();
        assert_eq!(state.storages.len(), 2);
        assert!(state.storages.iter().any(|value|
            value["mount_path"] == "/local/present" && value["disabled"] == true
                && value["remark"] == "original"));
        assert!(state.storages.iter().any(|value| value["mount_path"] == "/local/missing"));
        assert_eq!(state.requests.iter().filter(|req| req.as_str() == "POST /api/admin/storage/create").count(), 1);
        assert!(!state.requests.iter().any(|req| req.contains("/storage/delete") || req.contains("/storage/update")));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn test_pc_bug_017_caption_retries_anonymous_while_a_track_stalls() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let hits_for_server = hits.clone();
    let good = "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nRecovered captions.\n";
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let hits = hits_for_server.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                let mut has_cookie = false;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    has_cookie |= line.to_ascii_lowercase().starts_with("cookie: ");
                }
                let (code, body) = match (path.as_str(), has_cookie) {
                    ("/slow.vtt", true) => ("200 OK", ""),
                    ("/slow.vtt", false) => ("200 OK", ""),
                    (_, true) => ("429 Too Many Requests", ""),
                    (_, false) => ("200 OK", good),
                };
                hits.lock().unwrap().push((path.clone(), has_cookie, code, body.len()));
                if path == "/slow.vtt" && has_cookie {
                    tokio::time::sleep(std::time::Duration::from_secs(12)).await;
                }
                let response = format!(
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    let origin = format!("http://127.0.0.1:{port}");
    let tracks = crate::video_captions::webpage_caption_tracks(
        r#"<track kind="captions" srclang="en" src="/slow.vtt"><track kind="captions" srclang="en" src="/valid.vtt">"#,
        &origin,
    );
    assert_eq!(tracks.len(), 2);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::COOKIE, "fixture=synthetic".parse().unwrap());
    let authenticated = reqwest::Client::builder().no_proxy().default_headers(headers).build().unwrap();
    let anonymous = reqwest::Client::builder().no_proxy().build().unwrap();
    let downloaded = tokio::time::timeout(
        std::time::Duration::from_secs(9),
        crate::video_captions::download_caption_tracks_with_fallback(
            &authenticated, Some(&anonymous), &origin, tracks,
        ),
    ).await.unwrap().unwrap().unwrap();
    assert_eq!(downloaded.data.as_ref(), good.as_bytes());
    let hits = hits.lock().unwrap();
    assert!(hits.contains(&("/valid.vtt".to_string(), true, "429 Too Many Requests", 0)));
    assert!(hits.contains(&("/valid.vtt".to_string(), false, "200 OK", good.len())));
    assert!(hits.contains(&("/slow.vtt".to_string(), true, "200 OK", 0)));
    server.abort();
}

#[test]
fn test_pc_bug_017_caption_merge_keeps_a_fallback_within_the_request_budget() {
    let player = |source: &str, count: usize| {
        json!({
            "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": (0..count)
                .map(|i| json!({
                    "languageCode": "en",
                    "baseUrl": format!("https://www.youtube.com/api/timedtext?v=test&src={source}&i={i}")
                }))
                .collect::<Vec<_>>()
            }}
        })
    };
    let merged = merge_youtube_caption_tracks(
        youtube_caption_tracks(&player("primary", 12)),
        youtube_caption_tracks(&player("watch", 1)),
    );
    assert!(merged[0].url.as_ref().unwrap().as_str().contains("src=primary"));
    assert!(merged.iter().take(16).any(|track|
        track.url.as_ref().unwrap().as_str().contains("src=watch")));
}

#[tokio::test]
async fn test_pc_bug_016_youtube_caption_priority_and_empty_body_fallback() {
    // 1. 验证 merge_youtube_caption_tracks 严格把 InnerTube 轨道排在 /watch 轨道前面
    let watch_player = json!({
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": [
                    {"languageCode": "en", "kind": "asr", "baseUrl": "https://www.youtube.com/api/timedtext?v=test&src=watch_en"},
                    {"languageCode": "fr", "kind": "asr", "baseUrl": "https://www.youtube.com/api/timedtext?v=test&src=watch_fr"}
                ]
            }
        }
    });
    let innertube_player = json!({
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": [
                    {"languageCode": "en", "kind": "asr", "baseUrl": "https://www.youtube.com/api/timedtext?v=test&src=safari_en"}
                ]
            }
        }
    });
    let merged = merge_youtube_caption_tracks(
        youtube_caption_tracks(&innertube_player),
        youtube_caption_tracks(&watch_player),
    );
    let first_url = merged[0].url.as_ref().unwrap().as_str();
    assert!(
        first_url.contains("src=safari_en"),
        "InnerTube 有效轨道必须排在 /watch 轨道之前，实际首条: {first_url}"
    );

    // 1b. 验证多自动配音视频 (bn-orig/nl-orig/en-orig) 下 Windows yt-dlp 轨道优先命中原声语言，绝不被字母序 bn-orig 劫持
    #[cfg(windows)]
    {
        let multi_dub_info = json!({
            "language": "en",
            "automatic_captions": {
                "bn-orig": [{"ext": "vtt", "url": "https://www.youtube.com/api/timedtext?v=test&lang=bn"}],
                "nl-orig": [{"ext": "vtt", "url": "https://www.youtube.com/api/timedtext?v=test&lang=nl"}],
                "en-orig": [{"ext": "vtt", "url": "https://www.youtube.com/api/timedtext?v=test&lang=en"}]
            }
        });
        let win_tracks = crate::video_captions::ytdlp_caption_tracks(
            &multi_dub_info,
            "https://www.youtube.com/watch?v=-NFMsM2y0Vk",
        );
        assert!(
            win_tracks[0]
                .url
                .as_ref()
                .unwrap()
                .as_str()
                .contains("lang=en"),
            "多自动配音英文视频必须首选 en-orig，实际: {:?}",
            win_tracks[0].url
        );

        let ja_info = json!({
            "language": "ja",
            "automatic_captions": {
                "en-orig": [{"ext": "vtt", "url": "https://www.youtube.com/api/timedtext?v=test&lang=en"}],
                "ja-orig": [{"ext": "vtt", "url": "https://www.youtube.com/api/timedtext?v=test&lang=ja"}]
            }
        });
        let ja_tracks = crate::video_captions::ytdlp_caption_tracks(
            &ja_info,
            "https://www.youtube.com/watch?v=ja123456789",
        );
        assert!(
            ja_tracks[0]
                .url
                .as_ref()
                .unwrap()
                .as_str()
                .contains("lang=ja"),
            "日语原声视频必须首选 ja-orig，实际: {:?}",
            ja_tracks[0].url
        );
    }

    // 2. 启动本地回环 HTTP 服务：前 6 条轨道返回 HTTP 200 0 字节空响应（复现 YouTube /watch 故障），第 7 条返回完整 WEBVTT！
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hit_paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let hits_srv = hit_paths.clone();

    tokio::spawn(async move {
        let mut responses = HashMap::new();
        responses.insert(
            "/cap/good.vtt",
            "WEBVTT\n\n00:00:01.000 --> 00:00:03.500\nSoftware Factory real caption.\n",
        );
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits = hits_srv.clone();
            let good_body = responses["/cap/good.vtt"].to_string();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let req_path = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                hits.lock().unwrap().push(req_path.clone());
                let (status, body) = if req_path == "/cap/good.vtt" {
                    ("200 OK", good_body.as_str())
                } else {
                    ("200 OK", "")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/vtt; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    // 通过 webpage_caption_tracks 构造 6 条空响应轨道 + 第 7 条有效轨道（旧版 .take(4) 必失败！）
    let html = format!(
        r#"<video>
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty1.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty2.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty3.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty4.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty5.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/empty6.vtt">
            <track kind="captions" srclang="en" src="http://127.0.0.1:{port}/cap/good.vtt">
        </video>"#
    );
    let tracks =
        crate::video_captions::webpage_caption_tracks(&html, &format!("http://127.0.0.1:{port}/"));
    assert_eq!(tracks.len(), 7);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let cap_file = download_caption_tracks(&client, "https://www.youtube.com/watch?v=test", tracks)
        .await
        .expect("should skip 6 empty responses and succeed on 7th")
        .expect("caption file present");
    assert_eq!(cap_file.language, "en");
    assert_eq!(cap_file.extension, "vtt");
    assert!(
        std::str::from_utf8(&cap_file.data)
            .unwrap()
            .contains("Software Factory real caption.")
    );
    assert_eq!(hit_paths.lock().unwrap().len(), 7);
}

#[tokio::test]
async fn test_pc_bug_016_ts_to_faststart_mp4_remux_and_head_tail_duration_probe() {
    // 1. 验证夸克 API duration 字段提取（兼容秒与毫秒）
    assert_eq!(
        extract_quark_api_duration_sec(&json!({"data": {"video_info": {"duration": 1224}}})),
        Some(1224.0)
    );
    assert_eq!(
        extract_quark_api_duration_sec(&json!({"data": {"video_list": [{"video_info": {"duration": 1224000}}]}})),
        Some(1224.0)
    );

    // 2. 验证 fMP4 init segment 的 mvhd/mehd 时长回写
    fn make_atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    let mut mvhd_body = vec![0u8; 100];
    mvhd_body[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale = 1000
    let mehd_body = vec![0u8; 8];
    let mut init_fmp4 = make_atom(
        b"moov",
        &[
            make_atom(b"mvhd", &mvhd_body),
            make_atom(b"mvex", &make_atom(b"mehd", &mehd_body)),
        ]
        .concat(),
    );
    let seg_durs = [duration_micros("5.0"), duration_micros("7.5")];
    assert!(patch_fmp4_init_duration(&mut init_fmp4, &seg_durs));
    let probed_fmp4 = probe_media_duration_from_head_tail(&init_fmp4, &[]).expect("fmp4 dur");
    assert!((probed_fmp4 - 12.5).abs() < 0.05);

    // 生成真实 H.264/AAC HLS 样本。FFmpeg 缺失会让媒体回归明确失败。
    let bin_candidates = [
        PathBuf::from(r"F:\Pure series\PureCloud\Release\data\bin"),
        PathBuf::from(r"F:\AI_Workspace\Projects\Pure series\PureCloud\Release\data\bin"),
    ];
    let bundled = bin_candidates
        .into_iter()
        .find(|d| d.join("ffmpeg.exe").is_file() && d.join("ffprobe.exe").is_file());
    let ffmpeg = bundled.as_ref().map_or_else(|| PathBuf::from("ffmpeg"), |d| d.join("ffmpeg.exe"));
    let ffprobe = bundled.map_or_else(|| PathBuf::from("ffprobe"), |d| d.join("ffprobe.exe"));

    let tmp_dir = unique_temp_dir("ts_remux");
    let seg_pattern = tmp_dir.join("seg_%03d.ts");
    let m3u8_path = tmp_dir.join("index.m3u8");
    let concat_ts_path = tmp_dir.join("concat_raw.mp4");
    let remuxed_mp4_path = tmp_dir.join("remuxed.mp4");

    let gen_status = std::process::Command::new(&ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=6",
            "-c:v",
            "libx264",
            "-profile:v",
            "high",
            "-bf",
            "2",
            "-g",
            "30",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
            &seg_pattern.to_string_lossy(),
            &m3u8_path.to_string_lossy(),
        ])
        .status()
        .expect("run ffmpeg to synthesize multi-segment MPEG-TS HLS");
    assert!(gen_status.success(), "ffmpeg 合成多段 MPEG-TS 样本失败");

    // 按真实 YouTube Android 旧路径将 3 个 .ts 分片首尾拼接成伪装 .mp4
    let mut concat_bytes = Vec::new();
    for idx in 0..3 {
        let seg_p = tmp_dir.join(format!("seg_{idx:03}.ts"));
        assert!(seg_p.is_file(), "缺少合成的 TS 分片 {}", seg_p.display());
        concat_bytes.extend_from_slice(&std::fs::read(&seg_p).unwrap());
    }
    std::fs::write(&concat_ts_path, &concat_bytes).unwrap();

    // 3a. 验证存量拼接 .ts-in-.mp4 仅靠头尾 64KB 切片即可算出精确总时长（无需重新下载！）
    let win = concat_bytes.len().min(65_536);
    let head = &concat_bytes[..win];
    let tail = &concat_bytes[concat_bytes.len() - win..];
    let ts_dur = probe_media_duration_from_head_tail(head, tail)
        .expect("head/tail probe must recover duration from concatenated .ts");
    assert!(
        (ts_dur - 6.0).abs() < 0.5,
        "存量 .ts 头尾探测时长应接近 6.0s，实际: {ts_dur}"
    );
    assert!(probe_media_duration_from_head_tail(head, &[]).is_none());
    assert!(concat_bytes.len() > 262_144);
    let media = Arc::new(concat_bytes);
    let media_for_server = media.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut hits = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /legacy.mp4 "));
            let mut range = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("range") {
                        range = value.trim().to_owned();
                    }
                }
            }
            let (start, end) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            let start = start.parse::<usize>().unwrap();
            let end = end.parse::<usize>().unwrap().min(media_for_server.len() - 1);
            let body = &media_for_server[start..=end];
            hits.push((start, end, 206, body.len()));
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                media_for_server.len(),
                body.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        }
        hits
    });
    let client = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(4)).build().unwrap();
    let duration = probe_remote_media_duration(&client, &format!("http://127.0.0.1:{port}/legacy.mp4")).await.unwrap();
    assert!((duration - 6.0).abs() < 0.5, "HTTP Range duration {duration}");
    assert_eq!(server.await.unwrap(), vec![
        (0, 262_143, 206, 262_144),
        (media.len() - 262_144, media.len() - 1, 206, 262_144),
    ]);

    let ac3_ts = tmp_dir.join("source_ac3.ts");
    let forbidden_output = tmp_dir.join("discarded_audio.mp4");
    assert!(std::process::Command::new(&ffmpeg)
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(&concat_ts_path)
        .args(["-map", "0:v:0", "-map", "0:a:0", "-c:v", "copy", "-c:a", "ac3", "-f", "mpegts"])
        .arg(&ac3_ts)
        .status().unwrap().success());
    let ac3_input = std::fs::read(&ac3_ts).unwrap();
    let ac3_probe = std::process::Command::new(&ffprobe)
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"])
        .arg(&ac3_ts).output().unwrap();
    assert!(ac3_probe.status.success());
    assert!(String::from_utf8_lossy(&ac3_probe.stdout).lines().any(|s| s == "ac3"));
    assert!(matches!(
        remux_ts_file_to_faststart_mp4(&ac3_ts, &forbidden_output).unwrap(),
        RemuxOutcome::Skipped(_)
    ));
    assert!(!forbidden_output.exists());
    assert_eq!(std::fs::read(&ac3_ts).unwrap(), ac3_input);

    // 3b. 验证纯 Rust ts_to_mp4 无损转封装为真正 Faststart MP4
    let outcome = remux_ts_file_to_faststart_mp4(&concat_ts_path, &remuxed_mp4_path)
        .expect("remux ts to faststart mp4");
    match outcome {
        RemuxOutcome::Remuxed {
            output_bytes,
            duration_secs,
            video_frames,
            audio_frames,
            width,
            height,
        } => {
            assert!(output_bytes > 10_000);
            assert!((duration_secs - 6.0).abs() < 0.4, "封装时长异常: {duration_secs}");
            assert!(video_frames >= 170, "视频帧数异常: {video_frames}");
            assert!(audio_frames >= 250, "音频帧数异常: {audio_frames}");
            assert_eq!((width, height), (640, 360));
        }
        RemuxOutcome::Skipped(reason) => panic!("合法 H.264+AAC MPEG-TS 不应被跳过: {reason}"),
    }

    // 3c. 验证产出 MP4 文件头即为 ftyp + moov (Faststart)，且头 64KB 即可探测出精确时长
    let remuxed_head = &std::fs::read(&remuxed_mp4_path).unwrap()[..65_536.min(
        std::fs::metadata(&remuxed_mp4_path).unwrap().len() as usize,
    )];
    assert_eq!(&remuxed_head[4..8], b"ftyp");
    let mp4_head_dur =
        probe_media_duration_from_head_tail(remuxed_head, &[]).expect("faststart mp4 head dur");
    assert!((mp4_head_dur - 6.0).abs() < 0.4);

    // 3d. 用真实 ffprobe 校验容器格式、双轨编解码器与精确时长
    let probe_out = std::process::Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
            &remuxed_mp4_path.to_string_lossy(),
        ])
        .output()
        .expect("run ffprobe on remuxed mp4");
    assert!(
        probe_out.status.success(),
        "ffprobe 解析转封装 MP4 失败: {}",
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let probe_json: Value = serde_json::from_slice(&probe_out.stdout).expect("parse ffprobe json");
    let fmt_name = probe_json
        .pointer("/format/format_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        fmt_name.contains("mp4"),
        "转封装容器必须为标准 mp4，实际: {fmt_name}"
    );
    let ffprobe_dur: f64 = probe_json
        .pointer("/format/duration")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    assert!(
        (ffprobe_dur - 6.0).abs() < 0.4,
        "ffprobe 报告时长应接近 6.0s，实际: {ffprobe_dur}"
    );
    let streams = probe_json
        .get("streams")
        .and_then(Value::as_array)
        .expect("streams array");
    assert!(streams
        .iter()
        .any(|s| s["codec_type"] == "video" && s["codec_name"] == "h264"));
    assert!(streams
        .iter()
        .any(|s| s["codec_type"] == "audio" && s["codec_name"] == "aac"));

    // 3e. 真实随机时间点 Seek 校验（跳至 3.8 秒精准解帧）
    let seek_status = std::process::Command::new(&ffmpeg)
        .args([
            "-v",
            "error",
            "-ss",
            "3.8",
            "-i",
            &remuxed_mp4_path.to_string_lossy(),
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ])
        .status()
        .expect("run ffmpeg seek check");
    assert!(seek_status.success(), "转封装后的 MP4 在 3.8s 处随机 Seek 失败");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
