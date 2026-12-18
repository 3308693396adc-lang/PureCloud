//! PC-BUG-006 回归测试：内置便携登录窗口 WebView2 `HRESULT(0x8007139F)` 拉起失败、
//! YouTube「已登录仍提示登录」误导提示、yt-dlp 过旧自升级判定与 Cookie 粘贴脏数据防护。
//!
//! 第 1 层（Mock / 本机 TCP 回环）测试：真实启动 127.0.0.1 HTTP 服务并断言请求流水与响应载荷。

use crate::config::ProxyMode;
use crate::mobile_video_engine::{
    build_youtube_innertube_client, resolve_youtube_native_with_endpoint,
    youtube_native_block_message_for,
};
use crate::paths::AppPaths;
use crate::proxy::{ResolvedProxy, SystemProxyInfo};
use crate::video_ingest::{
    check_video_compliance_error_pub, get_video_auth_status, is_valid_cookie_name,
    load_matching_cookies_for_domain, save_video_auth_cookies, ytdlp_stderr_suggests_outdated,
    ytdlp_update_output_indicates_upgraded,
};
use reqwest::cookie::CookieStore;
use reqwest::Url;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn sandbox_paths(tag: &str) -> AppPaths {
    let dir = std::env::temp_dir().join(format!("pc_bug_006_{tag}_{}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).expect("create sandbox dir");
    AppPaths {
        release_dir: dir.clone(),
        bin_dir: dir.join("bin"),
        data_dir: dir.clone(),
        temp_dir: dir.join("temp"),
        webview_dir: dir.join("webview2"),
        config_file: dir.join("cloudglass_config.json"),
        bridge_config_file: dir.join("companion_bridge.json"),
        video_cookies_file: dir.join("video_cookies.txt"),
    }
}

fn direct_proxy() -> ResolvedProxy {
    ResolvedProxy {
        mode: ProxyMode::Direct,
        effective_proxy: None,
        no_proxy: "localhost,127.0.0.1,::1".to_string(),
        source_label: "pc-bug-006-test".to_string(),
        system_proxy: SystemProxyInfo::default(),
    }
}

/// 真实已登录用户的 Netscape Cookie 结构（值已脱敏），附带旧版写入的「把视频链接当 Cookie」脏行
const NETSCAPE_WITH_JUNK: &str = "# Netscape HTTP Cookie File\n\n\
.youtube.com\tTRUE\t/\tTRUE\t1812285463\tSAPISID\tredacted-sapisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1812285463\t__Secure-3PSID\tredacted-3psid\n\
.youtube.com\tTRUE\t/\tTRUE\t1812285448\thttps://youtu.be/yaLEGZuIIgE?si\tsR27UjhU_z4fyMeM\n";

#[test]
fn portable_env_plan_never_overrides_per_window_webview2_user_data_folder() {
    let p = AppPaths::resolve_early();
    let (sets, removes) = p.portable_webview_env_plan();

    // 根因锁：WEBVIEW2_USER_DATA_FOLDER 会覆盖登录窗 / 抖音探针的 data_directory，迫使其并入主窗口
    // 浏览器进程并以不同启动参数触发 0x8007139F（ERROR_INVALID_STATE）。必须清除而绝不能设置。
    assert!(
        sets.iter().all(|(k, _)| *k != "WEBVIEW2_USER_DATA_FOLDER"),
        "严禁通过环境变量统一覆盖 WebView2 用户数据目录: {sets:?}"
    );
    assert_eq!(removes, vec!["WEBVIEW2_USER_DATA_FOLDER"]);

    // 零 C 盘污染：TEMP / TMP 仍锁定在受控便携临时目录
    let temp_targets: Vec<&PathBuf> = sets
        .iter()
        .filter(|(k, _)| *k == "TEMP" || *k == "TMP")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(temp_targets.len(), 2);
    assert!(temp_targets.iter().all(|v| **v == p.temp_dir));
    assert!(!p.temp_dir.to_string_lossy().to_lowercase().contains("\\appdata\\"));
}

#[test]
fn pasting_video_link_as_cookie_is_rejected_and_junk_rows_are_purged() {
    let paths = sandbox_paths("cookie_paste");

    // 1. 剪贴板里的视频链接被误当成 Cookie 粘贴：必须拒绝且不落盘
    let err = save_video_auth_cookies(
        &paths,
        "https://youtu.be/yaLEGZuIIgE?si=sR27UjhU_z4fyMeM",
        Some("youtube"),
        true,
    )
    .expect_err("视频链接不应被解析为 Cookie");
    assert!(err.contains("链接"), "提示应指出粘贴的是链接: {err}");
    assert!(!paths.video_cookies_file.exists(), "拒绝时不得写入 video_cookies.txt");

    // 2. 旧版已写入的脏行在读取时被过滤，合法登录 Cookie 保留
    std::fs::write(&paths.video_cookies_file, NETSCAPE_WITH_JUNK).unwrap();
    let status = get_video_auth_status(&paths);
    assert!(status.configured);
    assert_eq!(status.cookie_count, 2, "仅保留 SAPISID 与 __Secure-3PSID 两条合法 Cookie");
    let matched = load_matching_cookies_for_domain(&paths, "www.youtube.com");
    let names: Vec<&str> = matched.iter().map(|(n, _, _)| n.as_str()).collect();
    assert_eq!(names, vec!["SAPISID", "__Secure-3PSID"]);

    // 3. 合法的浏览器请求头 Cookie 键值对依旧可正常保存（并清洗掉脏行后重写）
    let st = save_video_auth_cookies(&paths, "SID=abc; HSID=def", Some("youtube"), true).unwrap();
    assert_eq!(st.cookie_count, 2 + 2 * 2, "SID/HSID 分别写入 .youtube.com 与 .google.com");
    let rewritten = std::fs::read_to_string(&paths.video_cookies_file).unwrap();
    assert!(!rewritten.contains("https://youtu.be"), "重写后不得残留脏 Cookie 行");

    assert!(is_valid_cookie_name("__Secure-3PSID"));
    assert!(is_valid_cookie_name("ST-3opvp5"));
    assert!(!is_valid_cookie_name("https://youtu.be/yaLEGZuIIgE?si"));
    assert!(!is_valid_cookie_name("bad name"));
    assert!(!is_valid_cookie_name(""));
    let _ = std::fs::remove_dir_all(&paths.data_dir);
}

/// 实测 yt-dlp 2026.10.26 + Premium 账号 Cookie 解析 youtu.be/yaLEGZuIIgE 的真实 stderr 片段
const REAL_STDERR_N_CHALLENGE: &str = "WARNING: [youtube] [jsc] Error solving n challenge request using \"node\" provider: Error running node process (returncode: 1)\n\
WARNING: [youtube] yaLEGZuIIgE: n challenge solving failed: Some formats may be missing. Ensure you have a supported JavaScript runtime and challenge solver script distribution installed.\n\
WARNING: Only images are available for download. use --list-formats to see them\n\
ERROR: [youtube] yaLEGZuIIgE: Requested format is not available. Use --list-formats for a list of available formats\n";

const REAL_STDERR_ROTATED: &str = "WARNING: [youtube] The provided YouTube account cookies are no longer valid. They have likely been rotated in the browser as a security measure.\n\
ERROR: [youtube] yaLEGZuIIgE: Sign in to confirm you\u{2019}re not a bot. This helps protect our community. Use --cookies-from-browser or --cookies for the authentication.\n";

#[test]
fn ytdlp_outdated_and_rotated_cookie_errors_get_accurate_guidance() {
    assert!(ytdlp_stderr_suggests_outdated(REAL_STDERR_N_CHALLENGE));
    assert!(!ytdlp_stderr_suggests_outdated(REAL_STDERR_ROTATED));
    assert!(!ytdlp_stderr_suggests_outdated("ERROR: Sign in to confirm you're not a bot"));

    let outdated_msg = check_video_compliance_error_pub(REAL_STDERR_N_CHALLENGE, true);
    assert!(outdated_msg.contains("yt-dlp 版本过旧"), "{outdated_msg}");
    assert!(!outdated_msg.contains("尚未登录"), "已登录用户不得被提示未登录: {outdated_msg}");

    let rotated_msg = check_video_compliance_error_pub(REAL_STDERR_ROTATED, true);
    assert!(rotated_msg.contains("已失效"), "{rotated_msg}");
    assert!(rotated_msg.contains("弹出内置窗口一键登录"));

    // 非 YouTube 专属错误仅保留 ERROR 行，不把 WARNING 噪音整段抛给用户
    let generic = check_video_compliance_error_pub(
        "WARNING: noisy warning\nERROR: [generic] Unsupported URL: https://example.com/x\n",
        false,
    );
    assert_eq!(generic, "解析视频信息失败: ERROR: [generic] Unsupported URL: https://example.com/x");

    assert!(ytdlp_update_output_indicates_upgraded(
        "Current version: stable@2026.10.26\nUpdating to stable@2026.12.06 ...\nUpdated yt-dlp to stable@2026.12.06 from yt-dlp/yt-dlp\n"
    ));
    assert!(!ytdlp_update_output_indicates_upgraded(
        "Latest version: stable@2026.12.06\nyt-dlp is up to date (stable@2026.12.06 from yt-dlp/yt-dlp)\n"
    ));
}

#[test]
fn youtube_bot_gate_message_stops_asking_logged_in_users_to_log_in_again() {
    let mobile = youtube_native_block_message_for("Sign in to confirm you\u{2019}re not a bot", true, true);
    assert!(mobile.contains("VPN"), "{mobile}");
    assert!(mobile.contains("桌面端"), "{mobile}");
    assert!(mobile.contains("重新登录也无效"), "{mobile}");
    assert!(!mobile.contains("弹出内置窗口一键登录"), "重新登录无法通过机器人闸门，不得再引导登录形成死循环: {mobile}");

    let desktop = youtube_native_block_message_for("", false, false);
    assert!(desktop.contains("yt-dlp"), "{desktop}");
    assert!(!desktop.contains("重新登录也无效"));

    // 非机器人闸门（如会员专享）仍沿用原合规提示
    let members = youtube_native_block_message_for("Join this channel to get access to members-only content", true, true);
    assert!(members.contains("会员"), "{members}");
}

#[test]
fn youtube_innertube_session_never_carries_account_cookies() {
    let paths = sandbox_paths("innertube_jar");
    std::fs::write(&paths.video_cookies_file, NETSCAPE_WITH_JUNK).unwrap();
    assert!(
        !load_matching_cookies_for_domain(&paths, "www.youtube.com").is_empty(),
        "前置条件：本地确有已绑定的 YouTube 账号 Cookie"
    );

    let (_client, jar) = build_youtube_innertube_client(&direct_proxy(), &paths).unwrap();
    let yt = Url::parse("https://www.youtube.com/youtubei/v1/player").unwrap();
    assert!(
        jar.cookies(&yt).is_none(),
        "ANDROID_VR/IOS 等免 JS 客户端携带账号 Cookie 会被 InnerTube 以 HTTP 400 拒绝"
    );
    let _ = std::fs::remove_dir_all(&paths.data_dir);
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    request_line: String,
    headers_lower: String,
    body: String,
}

#[tokio::test]
async fn youtube_native_loopback_tries_all_clients_anonymously_and_reports_bot_gate() {
    let paths = sandbox_paths("innertube_loopback");
    std::fs::write(&paths.video_cookies_file, NETSCAPE_WITH_JUNK).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured: Arc<StdMutex<Vec<CapturedRequest>>> = Arc::new(StdMutex::new(Vec::new()));
    let cap = captured.clone();
    let response_body = r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot"}}"#;

    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let len = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        let body = String::from_utf8_lossy(&buf[pos + 4..pos + 4 + len]).to_string();
                        cap.lock().unwrap().push(CapturedRequest {
                            request_line: head.lines().next().unwrap_or("").to_string(),
                            headers_lower: head.to_ascii_lowercase(),
                            body,
                        });
                        break;
                    }
                }
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let endpoint = format!("http://{addr}/youtubei/v1/player?prettyPrint=false");
    let err = match resolve_youtube_native_with_endpoint(
        "https://youtu.be/yaLEGZuIIgE?si=sR27UjhU_z4fyMeM",
        &paths,
        &direct_proxy(),
        &endpoint,
    )
    .await
    {
        Ok(_) => panic!("回环服务只返回 LOGIN_REQUIRED，不应解析成功"),
        Err(e) => e,
    };
    server.await.unwrap();

    let reqs = captured.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4, "应依次尝试 4 个免 JS InnerTube 客户端: {reqs:?}");
    let expected_clients = ["ANDROID_VR", "IOS", "TVHTML5_SIMPLY_EMBEDDED_PLAYER", "MWEB"];
    for (req, client) in reqs.iter().zip(expected_clients) {
        assert!(req.request_line.starts_with("POST /youtubei/v1/player"), "{}", req.request_line);
        let v: serde_json::Value = serde_json::from_str(&req.body).expect("请求体为 JSON");
        assert_eq!(v["videoId"], "yaLEGZuIIgE");
        assert_eq!(v["context"]["client"]["clientName"], client);
        assert!(!req.headers_lower.contains("\r\ncookie:"), "{client} 不得携带账号 Cookie");
        assert!(!req.headers_lower.contains("\r\nauthorization:"), "{client} 不得携带 SAPISIDHASH");
    }

    // 响应载荷中的机器人闸门原因被如实映射，不再误导「请重新登录」
    assert!(err.contains("not a bot"), "{err}");
    assert!(err.contains("VPN"), "{err}");
    assert!(err.contains("重新登录也无效"), "已绑定账号时需说明登录无效: {err}");
    assert!(!err.contains("当前尚未登录该站点"), "{err}");
    let _ = std::fs::remove_dir_all(&paths.data_dir);
}
