use crate::companion_bridge::{
    build_unified_cgbridge_uri, BridgeAppRevisions, CompanionBridgeConfig, SyncHub,
};
use crate::storage::{CloudDriveKind, MountedDriveSummary};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn resolve_golden_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("PURE_SERIES_GOLDEN_DIR") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return p;
        }
    }
    if let Ok(root) = std::env::var("PURE_SERIES_ROOT") {
        let p = Path::new(&root).join("contracts").join("golden_fixtures");
        if p.exists() {
            return p;
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest_dir
            .join("..")
            .join("..")
            .join("contracts")
            .join("golden_fixtures"),
        manifest_dir
            .join("..")
            .join(".governance")
            .join("contracts")
            .join("golden_fixtures"),
        PathBuf::from(r"F:\AI_Workspace\Projects\Pure series\contracts\golden_fixtures"),
    ];
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    panic!("无法定位共享 Golden Fixtures 目录 contracts/golden_fixtures");
}

fn load_golden(name: &str) -> Value {
    let p = resolve_golden_dir().join(name);
    let raw = std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("读取 Golden fixture 失败 ({}): {e}", p.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("解析 Golden fixture JSON 失败 ({}): {e}", p.display()))
}

#[test]
fn golden_01_pairing_uri_matches_rust_producer() {
    let g = load_golden("01_pairing_uri_v3.json");
    let inp = &g["input"];
    let mut cfg = CompanionBridgeConfig::default();
    cfg.bridge_token = inp["bridge_token"].as_str().unwrap().to_string();
    cfg.sync_root = inp["sync_root"].as_str().unwrap().to_string();
    cfg.pureview_root = inp["pureview_root"].as_str().unwrap().to_string();
    cfg.pureread_root = inp["pureread_root"].as_str().unwrap().to_string();
    cfg.purenote_root = inp["purenote_root"].as_str().unwrap().to_string();
    cfg.notes_root = cfg.purenote_root.clone();
    cfg.media_root = cfg.pureview_root.clone();

    let generated = build_unified_cgbridge_uri(
        inp["primary_endpoint"].as_str().unwrap(),
        inp["local_endpoint"].as_str().unwrap(),
        inp["lan_endpoint"].as_str(),
        inp["ts_endpoint"].as_str(),
        inp["openlist_url"].as_str().unwrap(),
        &cfg,
    );
    let expected_uri = g["pairing_uri"].as_str().unwrap();
    assert_eq!(
        generated, expected_uri,
        "Rust 生产的 cgbridge://connect 配对串必须与共享 Golden 样本 01_pairing_uri_v3.json 逐字符一致"
    );
}

#[test]
fn golden_02_health_mounted_drives_and_revisions_roundtrip() {
    let g = load_golden("02_health_response_v2.json");
    let resp = &g["response"];

    // 1. 校验 drives 数组严格匹配 Rust 真实结构体 MountedDriveSummary 序列化/反序列化
    let drives_val = &resp["drives"];
    let drives: Vec<MountedDriveSummary> =
        serde_json::from_value(drives_val.clone()).expect("drives 必须可反序列化为 MountedDriveSummary");
    assert_eq!(drives.len(), 3);
    assert_eq!(drives[0].kind, CloudDriveKind::Gdrive);
    assert_eq!(drives[1].kind, CloudDriveKind::Quark);
    assert!(drives[1].auth_expired);
    assert_eq!(drives[2].kind, CloudDriveKind::Aliyun);
    assert!(drives[2].disabled);

    let reserialized_drives = serde_json::to_value(&drives).unwrap();
    assert_eq!(
        reserialized_drives, *drives_val,
        "MountedDriveSummary 序列化结果与 Golden 样本 02_health_response_v2.json 不一致"
    );

    // 2. 校验 auth_warnings 对象数组遵循 companion_bridge.rs 生产规则
    let expected_warnings: Vec<Value> = drives
        .iter()
        .filter(|d| !d.disabled && !d.status.eq_ignore_ascii_case("work"))
        .map(|d| {
            serde_json::json!({
                "mount_path": d.mount_path,
                "kind": d.kind,
                "auth_expired": d.auth_expired,
                "message": d.status_message,
            })
        })
        .collect();
    assert_eq!(
        Value::Array(expected_warnings),
        resp["auth_warnings"],
        "auth_warnings 对象数组必须与 Rust 过滤生产规则完全一致"
    );

    // 3. 校验 revisions 结构体往返一致
    let revs: BridgeAppRevisions =
        serde_json::from_value(resp["revisions"].clone()).expect("revisions 必须可反序列化为 BridgeAppRevisions");
    assert_eq!(revs.pureview, 17);
    assert_eq!(revs.pureread, 29);
    assert_eq!(revs.purenote, 42);
    assert_eq!(serde_json::to_value(&revs).unwrap(), resp["revisions"]);
}

#[tokio::test]
async fn golden_04_sync_watch_restart_self_heal_matches_synchub() {
    let g = load_golden("04_sync_watch_restart_self_heal.json");
    let cases = g["cases"].as_array().unwrap();
    let tmp_dir = std::env::temp_dir().join(format!(
        "purecloud_golden_synchub_{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&tmp_dir);

    for (idx, c) in cases.iter().enumerate() {
        let app = c["app"].as_str().unwrap();
        let since_rev = c["since_rev"].as_u64().unwrap();
        let server_rev = c["server_current_rev"].as_u64().unwrap();
        let expected = &c["expected_response"];

        let persist_file = tmp_dir.join(format!("revs_{idx}.json"));
        let seed = match app {
            "pureview" => BridgeAppRevisions {
                pureview: server_rev,
                pureread: 1,
                purenote: 1,
            },
            "pureread" => BridgeAppRevisions {
                pureview: 1,
                pureread: server_rev,
                purenote: 1,
            },
            _ => BridgeAppRevisions {
                pureview: 1,
                pureread: 1,
                purenote: server_rev,
            },
        };
        std::fs::write(&persist_file, serde_json::to_string(&seed).unwrap()).unwrap();

        let hub = SyncHub::with_persist_path(Some(persist_file.clone()));
        let (_, changed, rev, _) = hub.watch(app, since_rev, 1000).await.unwrap();
        assert_eq!(changed, expected["changed"].as_bool().unwrap());
        assert_eq!(rev, expected["revision"].as_u64().unwrap());
        let _ = std::fs::remove_file(&persist_file);
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
