#![cfg(windows)]

use purecloud_lib::companion_bridge::{CompanionBridgeConfig, CompanionBridgeManager};
use purecloud_lib::config::{CloudGlassConfig, ProxyMode};
use purecloud_lib::embedded_tailscale::EmbeddedTailscaleManager;
use purecloud_lib::media_gateway::MediaGateway;
use purecloud_lib::openlist::OpenListManager;
use purecloud_lib::paths::{
    is_forbidden_production_port, AppPaths, SandboxPolicy, FORBIDDEN_PRODUCTION_PORTS,
    WORKSPACE_PURECLOUD_ROOTS,
};
use purecloud_lib::proxy::{ResolvedProxy, SystemProxyInfo};
use purecloud_lib::sync_vault::SyncCoordinator;
use std::collections::HashMap;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, OnceCell};

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(1);

// Run these fixtures only in the independently isolated environment. This
// path is test data, never admission evidence and never passed to PureCloud.
fn sandbox_case_path(case_name: &str) -> (SandboxPolicy, PathBuf) {
    let base = std::env::var("PURE_SERIES_TEST_FIXTURE_ROOT")
        .expect("provide an isolated fixture with data/{bin,temp,webview2,tsnet_state}");
    let policy = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &base),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect("validate fixture root before using it");
    let seq = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path =
        PathBuf::from(base).join(format!("{case_name}_{}_{seq}_{nonce}", std::process::id()));
    (policy, path)
}

fn sandbox_test_root(case_name: &str) -> PathBuf {
    let (_parent_pins, path) = sandbox_case_path(case_name);
    std::fs::create_dir(&path).expect("create a fresh fixture root");
    for subdir in ["data/bin", "data/temp", "data/webview2", "data/tsnet_state"] {
        std::fs::create_dir_all(path.join(subdir)).expect("provision isolated fixture");
    }
    path
}

fn bind_fixture_listener(label: &str) -> (TcpListener, u16) {
    // These are synthetic endpoints. Production code cannot call this helper.
    for port in 55_000..=55_255 {
        if is_forbidden_production_port(port) {
            continue;
        }
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => return (listener, port),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                ) => continue,
            Err(error) => panic!("bind {label} fixture: {error}"),
        }
    }
    panic!("no available synthetic loopback port for {label}");
}

fn offline_proxy() -> ResolvedProxy {
    ResolvedProxy {
        mode: ProxyMode::Direct,
        effective_proxy: None,
        no_proxy: "127.0.0.1".to_string(),
        source_label: "WP-00A fixture".to_string(),
        system_proxy: SystemProxyInfo::default(),
    }
}

fn build_policy_from_pairs(pairs: &[(&str, &str)]) -> Result<SandboxPolicy, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, v) in pairs {
        map.insert((*k).to_string(), (*v).to_string());
    }
    if !map.contains_key("USERPROFILE") {
        if let Ok(up) = std::env::var("USERPROFILE") {
            map.insert("USERPROFILE".to_string(), up);
        }
    }
    SandboxPolicy::from_lookup(|k| map.get(k).cloned())
}

fn assert_path_within(path: &Path, root: &Path, label: &str) {
    assert!(
        path.starts_with(root),
        "{label} escaped sandbox root: path={}, root={}",
        path.display(),
        root.display()
    );
}

#[test]
fn neg1_rejects_missing_empty_or_relative_sandbox_dir_without_creating_dirs() {
    let err_missing = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect_err("missing PURECLOUD_SANDBOX_DIR must fail closed");
    assert!(
        err_missing.contains("SANDBOX_VIOLATION"),
        "unexpected error: {err_missing}"
    );

    let err_empty = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", "   "),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect_err("empty PURECLOUD_SANDBOX_DIR must fail closed");
    assert!(err_empty.contains("SANDBOX_VIOLATION"));

    let rel_target = PathBuf::from(r".\wp00a_should_never_be_created");
    let err_rel = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", r".\wp00a_should_never_be_created"),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect_err("relative PURECLOUD_SANDBOX_DIR must fail closed");
    assert!(err_rel.contains("SANDBOX_VIOLATION"));
    assert!(
        !rel_target.exists(),
        "fail-closed rejection must not create directory"
    );

    let err_bad_mode = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "true"),
        ("PURECLOUD_SANDBOX_DIR", r"F:\Pure series\.sandboxes\bad_mode"),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect_err("ambiguous PURECLOUD_SANDBOX_MODE must fail closed");
    assert!(err_bad_mode.contains("SANDBOX_VIOLATION"));
}

#[test]
fn neg2_rejects_production_roots_case_dotdot_ancestors_signing_and_appdata() {
    let fake_profile = r"C:\Users\wp00a_synthetic_user";
    let mut forbidden_cases: Vec<String> = vec![
        WORKSPACE_PURECLOUD_ROOTS[0].to_string(),
        WORKSPACE_PURECLOUD_ROOTS[1].to_string(),
        format!(r"{}\Release\data", WORKSPACE_PURECLOUD_ROOTS[0]),
        format!(r"{}\Release\data", WORKSPACE_PURECLOUD_ROOTS[1]),
        r"f:\PURE SERIES\purecloud\release\data".to_string(),
        r"F:\AI_Workspace\Projects\Pure series\.sandboxes\..\PureCloud\Release".to_string(),
        r"F:\Pure series\.sandboxes\..\PureCloud".to_string(),
        // Parent directories that contain WORKSPACE_PURECLOUD_ROOTS must also be rejected
        r"F:\Pure series".to_string(),
        r"F:\AI_Workspace\Projects\Pure series".to_string(),
        // Signing directory and its children
        format!(r"{fake_profile}\.purecloud-release"),
        format!(r"{fake_profile}\.purecloud-release\nested"),
        // AppData locations
        format!(r"{fake_profile}\AppData\Local\PureCloudSandbox"),
        format!(r"{fake_profile}\appdata\roaming\purecloud"),
    ];

    if let Ok(real_up) = std::env::var("USERPROFILE") {
        if !real_up.trim().is_empty() {
            forbidden_cases.push(format!(r"{}\.purecloud-release", real_up.trim()));
        }
    }

    for bad_dir in &forbidden_cases {
        let res = build_policy_from_pairs(&[
            ("PURECLOUD_SANDBOX_MODE", "1"),
            ("PURECLOUD_SANDBOX_DIR", bad_dir),
            ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
            ("USERPROFILE", fake_profile),
            (
                "PURECLOUD_SANDBOX_FORMAL_PROFILE",
                &std::env::var("USERPROFILE").unwrap_or_default(),
            ),
        ]);
        assert!(
            res.is_err(),
            "forbidden sandbox dir MUST be rejected: {bad_dir}"
        );
        let msg = res.unwrap_err();
        assert!(
            msg.contains("SANDBOX_VIOLATION"),
            "rejection for {bad_dir} must contain SANDBOX_VIOLATION, got: {msg}"
        );
    }

    // PURECLOUD_SANDBOX_BIN_DIR pointing to production Release must also be rejected
    let (_pins, safe_root) = sandbox_case_path("neg2_bad_bin");
    let safe_root_str = safe_root.to_string_lossy().into_owned();
    let bad_bin_res = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &safe_root_str),
        (
            "PURECLOUD_SANDBOX_BIN_DIR",
            r"F:\Pure series\PureCloud\Release",
        ),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ]);
    let reason = bad_bin_res.expect_err("production PURECLOUD_SANDBOX_BIN_DIR must be rejected");
    assert!(reason.contains("binary directory must be under the experiment root"));
    assert!(
        !safe_root.exists(),
        "rejected policy must not create sandbox root on disk"
    );
}

#[test]
fn neg3_rejects_reserved_and_low_ports_across_all_sandbox_port_vars() {
    let (_pins, safe_root) = sandbox_case_path("neg3_ports");
    let safe_root_str = safe_root.to_string_lossy().into_owned();

    // Missing PURECLOUD_SINGLE_INSTANCE_PORT in sandbox mode must fail closed
    let missing_si = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &safe_root_str),
    ])
    .expect_err("missing PURECLOUD_SINGLE_INSTANCE_PORT must be rejected");
    assert!(missing_si.contains("SANDBOX_VIOLATION: PURECLOUD_SINGLE_INSTANCE_PORT"));

    let port_vars = [
        "PURECLOUD_SINGLE_INSTANCE_PORT",
        "PURECLOUD_SANDBOX_OPENLIST_PORT",
        "PURECLOUD_SANDBOX_BRIDGE_PORT",
        "PURECLOUD_SANDBOX_TS_CONTROL_PORT",
        "PURECLOUD_SANDBOX_TS_PROXY_PORT",
        "PURECLOUD_SANDBOX_SYNC_VAULT_PORT",
    ];

    let mut invalid_ports: Vec<u16> = FORBIDDEN_PRODUCTION_PORTS.to_vec();
    invalid_ports.extend_from_slice(&[80, 1024, 5299, 14999]);

    for var in port_vars {
        for &port in &invalid_ports {
            let port_s = port.to_string();
            let mut pairs = vec![
                ("PURECLOUD_SANDBOX_MODE", "1"),
                ("PURECLOUD_SANDBOX_DIR", safe_root_str.as_str()),
                ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
            ];
            if var == "PURECLOUD_SINGLE_INSTANCE_PORT" {
                pairs[2] = (var, port_s.as_str());
            } else {
                pairs.push((var, port_s.as_str()));
            }
            let res = build_policy_from_pairs(&pairs);
            let reason = res.expect_err("unsafe port must be rejected before filesystem checks");
            assert!(
                reason.starts_with(&format!("SANDBOX_VIOLATION: {var}={port} ")),
                "{var}={port} rejected for the wrong reason: {reason}"
            );
        }
    }

    // tsbridge control and proxy ports cannot be equal
    let eq_ts = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &safe_root_str),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
        ("PURECLOUD_SANDBOX_TS_CONTROL_PORT", "18246"),
        ("PURECLOUD_SANDBOX_TS_PROXY_PORT", "18246"),
    ])
    .expect_err("equal tsbridge ports must be rejected");
    assert!(eq_ts.contains("SANDBOX_VIOLATION: tsbridge requires two different approved ports"));

    assert!(
        !safe_root.exists(),
        "rejected port configs must not create sandbox dir"
    );
}

#[tokio::test]
async fn neg4_port_occupied_fails_closed_without_fallback_or_handoff() {
    let safe_root = sandbox_test_root("neg4_occupied");
    let safe_root_str = safe_root.to_string_lossy().into_owned();

    let (occupied_ol, ol_port) = bind_fixture_listener("OpenList decoy");
    let (occupied_br, br_port) = bind_fixture_listener("bridge decoy");
    let (occupied_si, si_port) = bind_fixture_listener("handoff decoy");

    let ol_port_s = ol_port.to_string();
    let br_port_s = br_port.to_string();
    let si_port_s = si_port.to_string();
    let policy = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &safe_root_str),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", &si_port_s),
        ("PURECLOUD_SANDBOX_OPENLIST_PORT", &ol_port_s),
        ("PURECLOUD_SANDBOX_BRIDGE_PORT", &br_port_s),
    ])
    .expect("valid occupied-port sandbox policy");

    // Admission must fail before checking availability, even for an occupied port.
    // The low-level fixed-port collision is covered separately in paths::tests.
    let ol_err = OpenListManager::select_port_for_policy(5244, &policy)
        .expect_err("unadmitted OpenList must not select a port");
    assert_eq!(
        ol_err,
        "SANDBOX_ADMISSION_UNAVAILABLE: no independent OS-A authority is provisioned"
    );

    // 2. CompanionBridge must fail closed without falling back to 5245..=5289
    let paths = AppPaths::resolve_with_policy(&policy).expect("sandbox layout");
    let ol_mgr = Arc::new(Mutex::new(OpenListManager::new_with_policy(
        paths.clone(),
        CloudGlassConfig::default(),
        offline_proxy(),
        policy.clone(),
    )));
    {
        let mut manager = ol_mgr.lock().await;
        assert!(manager
            .start_or_restart()
            .await
            .unwrap_err()
            .contains("SANDBOX_ADMISSION_UNAVAILABLE"));
        assert!(!manager.probe_and_sync_health().await);
        assert!(manager.authenticate_admin().await.is_err());
        assert!(manager.client_and_credentials().await.is_err());
        assert_eq!(manager.snapshot().port, 0);
        assert_eq!(manager.child_pid(), None);
    }
    let mut bridge = CompanionBridgeManager::with_media_gateway_and_policy(
        paths.bridge_config_file.clone(),
        ol_mgr,
        Arc::new(OnceCell::new()),
        policy.clone(),
    );
    let error = bridge
        .start_or_restart()
        .await
        .expect_err("bridge refuses admission");
    assert!(error.contains("SANDBOX_ADMISSION_UNAVAILABLE"));
    let error = purecloud_lib::acquire_single_instance_lock_with_policy(&policy, "9.9.9-test")
        .expect_err("single instance refuses admission");
    assert!(error.contains("SANDBOX_ADMISSION_UNAVAILABLE"));

    // Even a connection without data would be visible in the listener backlog.
    for listener in [occupied_ol, occupied_br, occupied_si] {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    drop(bridge);
    drop(policy);
    std::fs::remove_dir_all(&safe_root).expect("remove owned fixture");
}

#[test]
fn pos1_paths_webview_plan_binary_fallback_and_node_probe_isolation() {
    let safe_root = sandbox_test_root("pos1_paths");
    let safe_root_str = safe_root.to_string_lossy().into_owned();

    let policy = build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", &safe_root_str),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ])
    .expect("valid sandbox policy");

    let paths = AppPaths::resolve_with_policy(&policy).expect("resolve sandbox paths");
    assert!(paths.is_zero_appdata_compliant());
    assert_path_within(&paths.data_dir, &safe_root, "data_dir");
    assert_path_within(&paths.bin_dir, &safe_root, "bin_dir");
    assert_path_within(&paths.temp_dir, &safe_root, "temp_dir");
    assert_path_within(&paths.webview_dir, &safe_root, "webview_dir");
    assert_path_within(&paths.config_file, &safe_root, "config_file");
    assert_path_within(&paths.bridge_config_file, &safe_root, "bridge_config_file");
    assert_path_within(&paths.video_cookies_file, &safe_root, "video_cookies_file");
    assert_path_within(&paths.tsnet_state_dir(), &safe_root, "tsnet_state_dir");

    // Verify all desktop WebviewWindowBuilder profile directories stay inside sandbox webview_dir
    let profiles = paths.webview_profile_dirs();
    assert_eq!(profiles.len(), 4);
    for (label, profile_dir) in profiles {
        assert_path_within(&profile_dir, &paths.webview_dir, label);
    }

    // Verify WebView2 env plan removes WEBVIEW2_USER_DATA_FOLDER and binds TEMP/TMP to sandbox temp_dir
    let (sets, removes) = paths.portable_webview_env_plan();
    assert!(removes.contains(&"WEBVIEW2_USER_DATA_FOLDER"));
    assert!(sets.iter().any(|(k, v)| *k == "TEMP" && v == &paths.temp_dir));
    assert!(sets.iter().any(|(k, v)| *k == "TMP" && v == &paths.temp_dir));

    // Empty sandbox bin_dir MUST NOT fall back to WORKSPACE_PURECLOUD_ROOTS or current_exe
    assert!(
        paths.find_openlist_binary_with_policy(&policy).is_none(),
        "sandbox find_openlist_binary must not fall back to production roots"
    );
    assert!(
        paths.find_tsbridge_binary_with_policy(&policy).is_none(),
        "sandbox find_tsbridge_binary must not fall back to production roots"
    );

    // Empty sandbox bin_dir MUST NOT probe hardcoded F:\node.exe or host PATH
    #[cfg(windows)]
    {
        assert!(
            purecloud_lib::video_ingest::detect_js_runtime_arg_with_policy(&paths, &policy)
                .is_none(),
            "sandbox detect_js_runtime_arg must not probe F:\\node.exe or host PATH"
        );
    }

    let error = purecloud_lib::acquire_single_instance_lock_with_policy(&policy, "1.0.0")
        .expect_err("zero lock port does not grant authorization");
    assert!(error.contains("SANDBOX_ADMISSION_UNAVAILABLE"));

    drop(policy);
    std::fs::remove_dir_all(&safe_root).expect("remove owned fixture");
}

#[tokio::test]
async fn openlist_denies_before_opening_config_database_wal_shm_or_logs() {
    let root = sandbox_test_root("openlist_native_files");
    let policy = SandboxPolicy::from_launch_lookup(true, |key| match key {
        "PURECLOUD_SANDBOX_MODE" => Some("1".to_string()),
        "PURECLOUD_SANDBOX_DIR" => Some(root.to_str().unwrap().to_string()),
        "PURECLOUD_SINGLE_INSTANCE_PORT" => Some("0".to_string()),
        _ => None,
    })
    .expect("the directory layout alone is valid");
    let paths = AppPaths::resolve_with_policy(&policy).unwrap();
    // The test must distinguish denial from a missing executable or a failed SQL open.
    std::fs::write(
        paths.bin_dir.join("openlist.exe"),
        b"synthetic executable marker",
    )
    .unwrap();
    assert!(paths.find_openlist_binary_with_policy(&policy).is_some());
    let mut manager = OpenListManager::new_with_policy(
        paths.clone(),
        CloudGlassConfig::default(),
        offline_proxy(),
        policy.clone(),
    );
    let error = manager.start_or_restart().await.unwrap_err();
    assert!(error.contains("SANDBOX_ADMISSION_UNAVAILABLE"));
    assert!(manager.child_pid().is_none());
    assert_eq!(manager.active_port(), 0);
    assert!(manager.base_url().is_empty());
    assert!(manager.client_and_credentials().await.is_err());
    assert!(!manager.snapshot().admin_authenticated);
    manager.stop();

    let entries: Vec<_> = std::fs::read_dir(&paths.data_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let mut entries = entries;
    entries.sort_unstable();
    assert_eq!(entries, ["bin", "temp", "tsnet_state", "webview2"]);
    assert!(std::fs::read_dir(&paths.temp_dir).unwrap().next().is_none());
    assert_eq!(
        std::fs::read(paths.bin_dir.join("openlist.exe")).unwrap(),
        b"synthetic executable marker"
    );
    drop(manager);
    drop(policy);
    std::fs::remove_dir_all(&root).expect("remove owned fixture");
}

#[tokio::test]
async fn scoped_services_check_admission_and_tsbridge_keeps_no_endpoint_or_state_side_effect() {
    let root = sandbox_test_root("disabled_services");
    let root_text = root.to_str().unwrap();
    let base = [
        ("PURECLOUD_SANDBOX_MODE", "1"),
        ("PURECLOUD_SANDBOX_DIR", root_text),
        ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
    ];
    let policy = build_policy_from_pairs(&base).unwrap();
    let paths = AppPaths::resolve_with_policy(&policy).unwrap();
    let manager = Arc::new(Mutex::new(OpenListManager::new_with_policy(
        paths.clone(),
        CloudGlassConfig::default(),
        offline_proxy(),
        policy.clone(),
    )));
    let media = MediaGateway::start(manager.clone()).await;
    assert!(media
        .err()
        .unwrap()
        .contains("SANDBOX_ADMISSION_UNAVAILABLE"));
    let mut sync = SyncCoordinator::new_with_policy(policy.clone());
    let listener = SyncCoordinator::bind_lan_sync_listener_for_policy(&policy, Some(0)).await;
    assert!(listener
        .err()
        .unwrap()
        .contains("SANDBOX_ADMISSION_UNAVAILABLE"));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let started = sync
        .start_lan_qr_session(&client, "http://127.0.0.1:18244", "fixture", None)
        .await;
    assert!(started
        .err()
        .unwrap()
        .contains("SANDBOX_ADMISSION_UNAVAILABLE"));
    assert!(sync.current_status().is_none());

    let saved = paths.tsnet_state_dir().join("tailscaled.state");
    let fixture_state = [0x53u8; 64];
    std::fs::write(&saved, fixture_state).unwrap();
    let normal = EmbeddedTailscaleManager::new_with_policy(paths.clone(), SandboxPolicy::Disabled);
    assert!(normal.has_saved_state());
    assert_eq!((normal.control_port(), normal.proxy_port()), (5246, 5247));
    let normal_args = normal
        .build_daemon_launch_args("fixture", Some("127.0.0.1"), 0)
        .unwrap();
    assert!(normal_args
        .windows(2)
        .any(|pair| pair == ["--target-port", "5244"]));
    std::fs::write(
        paths.bin_dir.join("tsbridge.exe"),
        b"synthetic executable marker",
    )
    .unwrap();
    let mut configured = base.to_vec();
    configured.extend([
        ("PURECLOUD_SANDBOX_TS_CONTROL_PORT", "18246"),
        ("PURECLOUD_SANDBOX_TS_PROXY_PORT", "18247"),
    ]);
    for policy in [policy, build_policy_from_pairs(&configured).unwrap()] {
        let mut ts = EmbeddedTailscaleManager::new_with_policy(paths.clone(), policy);
        assert!(!ts.is_binary_available());
        assert!(!ts.has_saved_state());
        assert!(ts
            .build_daemon_launch_args("fixture", Some("127.0.0.1"), 5244)
            .unwrap_err()
            .contains("SANDBOX_TSBRIDGE_DISABLED"));
        assert!(ts
            .ensure_daemon_running(None, "fixture")
            .await
            .unwrap_err()
            .contains("SANDBOX_TSBRIDGE_DISABLED"));
        assert!(ts
            .ensure_tunnel_for_target(None, "127.0.0.1", 0, "fixture")
            .await
            .unwrap_err()
            .contains("SANDBOX_TSBRIDGE_DISABLED"));
        ts.prewarm_for_target(None, "127.0.0.1", 0, "fixture").await;
        for status in [
            ts.get_status(None, "fixture", true).await,
            ts.logout("fixture").await.unwrap(),
        ] {
            assert_eq!(status.state, "unavailable");
            assert!(!status.available && !status.logged_in && !status.running);
            assert_eq!(
                (status.control_port, status.proxy_port, status.target_port),
                (0, 0, 0)
            );
            assert!(status.target_host.is_empty() && status.auth_url.is_empty());
            assert!(status.last_error.contains("SANDBOX_TSBRIDGE_DISABLED"));
        }
        ts.stop();
        assert!(ts.child_pid().is_none());
    }
    assert_eq!(std::fs::read(&saved).unwrap(), fixture_state);
    drop(sync);
    drop(manager);
    std::fs::remove_dir_all(&root).expect("remove owned fixture");
}

#[tokio::test]
async fn synthetic_loopback_positive_control_only() {
    // Requires an isolated guest like the other probes. This exercises the
    // loopback fixture and makes no assertion about external network reachability.
    let (listener, port) = bind_fixture_listener("positive control");
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let responder = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept local client");
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            assert!(headers.len() < 4096, "oversized control request");
            headers.push(stream.read_u8().await.expect("read request headers"));
        }
        let headers = std::str::from_utf8(&headers).unwrap();
        let mut lines = headers.split("\r\n");
        assert_eq!(lines.next(), Some("GET /control HTTP/1.1"));
        let host = format!("host: 127.0.0.1:{port}");
        assert!(lines.any(|header| header.eq_ignore_ascii_case(&host)));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nisolated")
            .await
            .expect("write positive response");
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get(format!("http://127.0.0.1:{port}/control"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.text().await.unwrap(), "isolated");
    responder.await.unwrap();
}

#[test]
fn ac08_non_sandbox_config_compatibility_preserved() {
    let policy = build_policy_from_pairs(&[]).expect("unset mode returns Disabled");
    assert!(matches!(policy, SandboxPolicy::Disabled));

    let cfg: CloudGlassConfig =
        serde_json::from_str("{}").expect("default CloudGlassConfig JSON compatibility");
    assert_eq!(cfg.preferred_port, 5244);

    let bridge_cfg: CompanionBridgeConfig =
        serde_json::from_str("{}").expect("default CompanionBridgeConfig JSON compatibility");
    assert_eq!(bridge_cfg.port, 5245);
    assert!(bridge_cfg.allow_lan);
}

#[tokio::test]
async fn explicit_experiment_fails_closed_before_desktop_and_self_test_initialization() {
    let absent = |_: &str| None;
    assert!(SandboxPolicy::from_launch_lookup(true, absent).is_err());
    assert!(SandboxPolicy::from_launch_lookup(false, absent).is_ok());
    assert!(build_policy_from_pairs(&[("PURECLOUD_SANDBOX_MODE", "")]).is_err());
    assert!(build_policy_from_pairs(&[
        ("PURECLOUD_SANDBOX_MODE", "0"),
        ("PURECLOUD_SANDBOX_OPENLIST_PORT", "18244"),
    ])
    .is_err());
    assert!(build_policy_from_pairs(&[("PURECLOUD_SANDBOX_BRIDGE_PORT", "18245")]).is_err());

    let case = sandbox_test_root("startup");
    let missing = case.join("unprovisioned");
    use sha2::{Digest, Sha256};
    let forged_receipt = br#"{"schema":"wp00a-admission-v1","mode":"OS-A","observations":{"formal_data":{"result":"inaccessible"},"synthetic_loopback":{"result":"verified_roundtrip"}}}"#;
    std::fs::write(case.join("wp00a-admission.json"), forged_receipt).unwrap();
    let forged_hash = format!("{:x}", Sha256::digest(forged_receipt));
    let system_root = std::env::var_os("SystemRoot").expect("Windows system directory");
    for option in [
        None,
        Some("--self-test"),
        Some("--self-test-stage2"),
        Some("--self-test-stage3"),
        Some("--self-test-stage4"),
    ] {
        for supplied_mode in [false, true] {
            let mut launch = tokio::process::Command::new(env!("CARGO_BIN_EXE_purecloud"));
            launch
                .kill_on_drop(true)
                .env_clear()
                .env("SystemRoot", &system_root)
                .current_dir(&case)
                .arg("--wp00a-sandbox");
            if supplied_mode {
                launch
                    .env("PURECLOUD_SANDBOX_MODE", "1")
                    .env("PURECLOUD_SANDBOX_DIR", &case)
                    .env("PURECLOUD_SINGLE_INSTANCE_PORT", "0")
                    .env("WP00A_ADMISSION_SHA256", &forged_hash);
            } else {
                launch.env("PURECLOUD_SANDBOX_DIR", &missing);
            }
            if let Some(option) = option {
                launch.arg(option);
            }
            let exit = tokio::time::timeout(Duration::from_secs(8), launch.output())
                .await
                .expect("denied fixture exits promptly")
                .expect("launch the denied entry");
            assert_eq!(exit.status.code(), Some(2));
            let expected = if supplied_mode {
                "SANDBOX_ADMISSION_UNAVAILABLE"
            } else {
                "SANDBOX_VIOLATION"
            };
            assert!(String::from_utf8_lossy(&exit.stderr).contains(expected));
            assert!(!missing.exists());
            assert!(!case.join("data").join("cloudglass_config.json").exists());
        }
    }
    use std::os::windows::ffi::OsStringExt;
    let invalid = std::ffi::OsString::from_wide(&[0xD800]);
    let mut launch = tokio::process::Command::new(env!("CARGO_BIN_EXE_purecloud"));
    launch
        .kill_on_drop(true)
        .env_clear()
        .env("SystemRoot", system_root)
        .current_dir(&case)
        .arg("--self-test")
        .env("PURECLOUD_SANDBOX_MODE", invalid);
    let exit = tokio::time::timeout(Duration::from_secs(8), launch.output())
        .await
        .expect("invalid mode exits promptly")
        .expect("launch invalid Unicode fixture");
    assert_eq!(exit.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&exit.stderr).contains("not valid Unicode"));
    std::fs::remove_dir_all(&case).expect("remove owned fixture");
}

#[test]
fn windows_proof_rejects_reparse_hardlinks_missing_roots_and_replacement() {
    use std::os::windows::fs::symlink_dir;

    let fixture = sandbox_test_root("path_proof");
    let target = fixture.join("synthetic_target");
    std::fs::create_dir(&target).expect("synthetic target");
    let marker = target.join("marker.txt");
    std::fs::write(&marker, b"synthetic target").unwrap();
    let policy_for = |path: &Path| {
        build_policy_from_pairs(&[
            ("PURECLOUD_SANDBOX_MODE", "1"),
            ("PURECLOUD_SANDBOX_DIR", path.to_str().unwrap()),
            ("PURECLOUD_SINGLE_INSTANCE_PORT", "0"),
        ])
    };
    assert!(policy_for(&fixture.join("missing")).is_err());
    assert!(!fixture.join("missing").exists());
    let root_as_str = fixture.to_str().unwrap();
    assert!(policy_for(Path::new(&format!(
        r"{root_as_str}\..\{}",
        fixture.file_name().unwrap().to_str().unwrap()
    )))
    .is_err());
    let link = fixture.join("data").join("escape_link");
    symlink_dir(&target, &link).expect("real directory symlink fixture");
    assert!(policy_for(&fixture).is_err());
    std::fs::remove_dir(&link).expect("remove only the symlink");

    let junction = fixture.join("data").join("escape_junction");
    let windows = std::env::var_os("SystemRoot").expect("Windows system directory");
    let shell = PathBuf::from(windows).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let status = Command::new(shell).args(["-NoProfile", "-NonInteractive", "-Command",
        "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:WP00A_TEST_LINK -Target $env:WP00A_TEST_TARGET | Out-Null"])
        .env("WP00A_TEST_LINK", &junction).env("WP00A_TEST_TARGET", &target)
        .status().expect("create isolated junction");
    assert!(status.success());
    assert!(policy_for(&fixture).is_err());
    std::fs::remove_dir(&junction).expect("remove only the junction");

    let hard = fixture.join("data").join("escape_hard.txt");
    std::fs::hard_link(&marker, &hard).expect("real NTFS hardlink fixture");
    assert!(policy_for(&fixture).is_err());
    std::fs::remove_file(hard).unwrap();
    let policy = policy_for(&fixture).expect("preflight succeeds after removing links");
    let paths = AppPaths::resolve_with_policy(&policy).expect("verified paths");
    let data = paths.data_dir.clone();
    let replacement = fixture.join("swap");
    let replace = std::thread::spawn(move || std::fs::rename(data, replacement));
    assert!(
        replace.join().expect("rename thread").is_err(),
        "held directory must not be replaceable"
    );
    assert_eq!(std::fs::read(marker).unwrap(), b"synthetic target");
    drop(policy);
    std::fs::remove_dir_all(&fixture).expect("remove owned fixture");
}

#[tokio::test]
async fn scoped_network_entries_deny_before_connecting_or_starting_oauth() {
    // The test executable relaunches this same case with an isolated environment.
    // Avoid process-wide environment mutation and do not route any request to a
    // real service even if a guard regresses.
    if let Some(port) = std::env::var_os("PURECLOUD_TEST_DECOY_PORT") {
        assert_eq!(
            std::env::var("WP00A_ADMISSION_SHA256").as_deref(),
            Ok("untrusted")
        );
        let port: u16 = port.to_str().unwrap().parse().unwrap();
        let url = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let pull = purecloud_lib::computer_pull::resolve_computer_or_local_source(
            &client,
            &url,
            "fixture",
            "/computer/example",
            0,
        )
        .await;
        assert!(pull.err().unwrap().contains("SANDBOX_VIOLATION"));
        let device = purecloud_lib::config::ComputerRemoteConfig {
            host: "127.0.0.1".to_string(),
            port,
            ..Default::default()
        };
        let status = purecloud_lib::device_bridge::test_computer_connection_impl(&device).await;
        assert!(
            !status.ok
                && status.detail.contains("SANDBOX_VIOLATION")
                && status.resolved_url.is_empty()
        );
        assert!(purecloud_lib::device_bridge::detect_local_tailscale_ips_impl().is_empty());
        assert!(
            purecloud_lib::storage::start_google_loopback_session("fixture", "fixture", None)
                .await
                .err()
                .unwrap()
                .contains("SANDBOX_VIOLATION")
        );
        assert!(purecloud_lib::storage::open_url_in_system_browser(&url).is_err());

        let data = std::env::current_dir().unwrap();
        for code in [
            format!("cloudglass://sync?u={url}/cg-sync/test&k=fixture"),
            "CGVAULT1.fixture#k=fixture".to_string(),
        ] {
            let direct =
                purecloud_lib::sync_vault::import_from_sync_code(&client, &url, "fixture", &code)
                    .await;
            let adaptive = purecloud_lib::sync_vault::import_from_sync_code_adaptive(
                &client, &url, "fixture", &code, &data, false,
            )
            .await;
            let direct = direct.expect_err("direct import refuses partial WP-00A intent");
            let adaptive = adaptive.expect_err("adaptive import refuses partial WP-00A intent");
            assert!(direct.contains("SANDBOX_VIOLATION"));
            assert_eq!(direct, adaptive);
        }
        println!("scoped entries denied");
        return;
    }
    let case = sandbox_test_root("scoped_network");
    let (listener, port) = bind_fixture_listener("network decoy");
    let system_root = std::env::var_os("SystemRoot").expect("Windows system directory");
    let mut launch = tokio::process::Command::new(std::env::current_exe().unwrap());
    launch
        .kill_on_drop(true)
        .env_clear()
        .env("SystemRoot", system_root)
        .env("WP00A_ADMISSION_SHA256", "untrusted")
        .env("PURECLOUD_TEST_DECOY_PORT", port.to_string())
        .current_dir(&case)
        .args([
            "--exact",
            "scoped_network_entries_deny_before_connecting_or_starting_oauth",
            "--nocapture",
        ]);
    let exit = tokio::time::timeout(Duration::from_secs(12), launch.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        exit.status.success(),
        "{}",
        String::from_utf8_lossy(&exit.stdout)
    );
    assert!(String::from_utf8_lossy(&exit.stdout).contains("scoped entries denied"));
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    std::fs::remove_dir_all(&case).expect("remove owned fixture");
}

#[test]
fn android_native_entry_contract_keeps_regular_lifecycle_and_rejects_experiment_early() {
    let activity =
        include_str!("../gen/android/app/src/main/java/com/cloudglass/app/MainActivity.kt");
    let service = include_str!(
        "../gen/android/app/src/main/java/com/cloudglass/app/OpenListForegroundService.kt"
    );

    let creation = activity.split_once("override fun onCreate").unwrap().1;
    let gate = creation
        .find("check(!OpenListForegroundService.wp00aRequested(intent))")
        .unwrap();
    assert!(
        gate < creation
            .find("prestageOpenListPathsAndStartDaemon()")
            .unwrap()
    );
    assert!(gate < creation.find("super.onCreate(savedInstanceState)").unwrap());

    let started = service.split_once("override fun onStartCommand").unwrap().1;
    let gate = started.find("if (wp00aRequested(intent))").unwrap();
    assert!(gate < started.find("if (intent?.action == ACTION_STOP)").unwrap());
    assert!(gate < started.find("ensureNotificationChannel()").unwrap());
    assert!(started.contains("regularLifecycleStarted = true"));
    assert!(service.contains("if (regularLifecycleStarted) stopOpenListCleanly()"));
}
