//! PC-BUG-008 回归测试：Android 端登录 YouTube 账号后直接解析视频（Cookie 域隔离防 `.google.com` 覆盖、
//! RFC 3174 `SAPISIDHASH` 鉴权、本地离线 JS 挑战解算桥接、HLS 原声优先过滤与 `/n/` / `sig` 重写、
//! 以及未登录/半登录/过期精准引导）。
//!
//! 第 1 层（Mock / 本机 TCP 回环）测试：真实启动 127.0.0.1 YouTube 与 JS 解算器双回环服务，
//! 严格校验请求路径、Cookie/Authorization/Bridge-Token 请求头、请求体与响应载荷。

use crate::config::ProxyMode;
use crate::mobile_video_engine::{
    build_youtube_sapisid_authorization, discover_youtube_solver_endpoint, extract_youtube_n_param,
    parse_youtube_hls_master_variants, resolve_youtube_native_with_options,
    rewrite_youtube_url_challenges, sha1_hex, NativeStreamSource, YoutubeResolveOptions,
    YoutubeSolverEndpoint,
};
use crate::paths::AppPaths;
use crate::proxy::{ResolvedProxy, SystemProxyInfo};
use crate::video_ingest::{
    has_any_youtube_or_google_cookies, has_valid_youtube_auth_cookies,
    load_matching_cookies_for_domain, load_youtube_session_cookies,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn sandbox_paths(tag: &str) -> AppPaths {
    let dir = std::env::temp_dir().join(format!("pc_bug_008_{tag}_{}", rand::random::<u32>()));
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
        source_label: "pc-bug-008-test".to_string(),
        system_proxy: SystemProxyInfo::default(),
    }
}

/// 真实复现场景：`.youtube.com` 与 `.google.com` 存在同名但不同值的 SAPISID / SID / __Secure-3PSID。
const MIXED_YT_AND_GOOGLE_COOKIES: &str = "# Netscape HTTP Cookie File\n\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\tSAPISID\tyt-real-sapisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-1PAPISID\tyt-real-1papisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-3PAPISID\tyt-real-3papisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\tSID\tyt-real-sid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-3PSID\tyt-real-3psid\n\
.google.com\tTRUE\t/\tTRUE\t1899999999\tSAPISID\tgoogle-decoy-sapisid\n\
.google.com\tTRUE\t/\tTRUE\t1899999999\tSID\tgoogle-decoy-sid\n\
.google.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-3PSID\tgoogle-decoy-3psid\n";

#[test]
fn youtube_cookies_never_polluted_by_google_domain_cookies() {
    let paths = sandbox_paths("cookie_isolation");
    std::fs::write(&paths.video_cookies_file, MIXED_YT_AND_GOOGLE_COOKIES).unwrap();

    let yt_only = load_youtube_session_cookies(&paths);
    assert_eq!(yt_only.get("SAPISID").map(String::as_str), Some("yt-real-sapisid"));
    assert_eq!(yt_only.get("SID").map(String::as_str), Some("yt-real-sid"));
    assert_eq!(
        yt_only.get("__Secure-3PSID").map(String::as_str),
        Some("yt-real-3psid")
    );
    assert!(has_valid_youtube_auth_cookies(&paths));
    assert!(has_any_youtube_or_google_cookies(&paths));

    let matched = load_matching_cookies_for_domain(&paths, "www.youtube.com");
    assert!(
        matched.iter().all(|(_, v, _)| !v.starts_with("google-decoy")),
        "绝不允许 .google.com 同名 Cookie 污染 .youtube.com 会话: {matched:?}"
    );
    assert_eq!(matched.len(), 5);

    // 仅含访客 Cookie 不得视为已登录 YouTube
    std::fs::write(
        &paths.video_cookies_file,
        "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1899999999\tVISITOR_INFO1_LIVE\tguest123\n.youtube.com\tTRUE\t/\tTRUE\t1899999999\tYSC\tguest456\n",
    )
    .unwrap();
    assert!(!has_valid_youtube_auth_cookies(&paths));
    assert!(has_any_youtube_or_google_cookies(&paths));

    // 仅含 .google.com（未跳转进入 YouTube 首页）亦不得视为有效 YouTube 会话
    std::fs::write(
        &paths.video_cookies_file,
        "# Netscape HTTP Cookie File\n.google.com\tTRUE\t/\tTRUE\t1899999999\tSAPISID\tgoogle-only\n.google.com\tTRUE\t/\tTRUE\t1899999999\tSID\tgoogle-only-sid\n",
    )
    .unwrap();
    assert!(!has_valid_youtube_auth_cookies(&paths));
    assert!(has_any_youtube_or_google_cookies(&paths));

    let _ = std::fs::remove_dir_all(&paths.data_dir);
}

#[test]
fn sha1_and_sapisidhash_match_rfc3174_and_youtube_spec() {
    // FIPS 180-4 / RFC 3174 官方标准向量
    assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );

    let mut cks = HashMap::new();
    cks.insert("SAPISID".to_string(), "test-sapisid".to_string());
    cks.insert("__Secure-1PAPISID".to_string(), "test-1p".to_string());
    cks.insert("__Secure-3PAPISID".to_string(), "test-3p".to_string());

    let ts = 1_796_700_000u64;
    let origin = "https://www.youtube.com";
    let auth = build_youtube_sapisid_authorization(&cks, origin, ts).expect("should build header");

    let expected_main = sha1_hex(format!("{ts} test-sapisid {origin}").as_bytes());
    let expected_1p = sha1_hex(format!("{ts} test-1p {origin}").as_bytes());
    let expected_3p = sha1_hex(format!("{ts} test-3p {origin}").as_bytes());
    assert_eq!(
        auth,
        format!("SAPISIDHASH {ts}_{expected_main} SAPISID1PHASH {ts}_{expected_1p} SAPISID3PHASH {ts}_{expected_3p}")
    );
}

#[test]
fn youtube_url_n_sig_rewrite_and_hls_original_audio_filter() {
    let hls_url = "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/96/n/RAW_HLS_N/file/index.m3u8";
    assert_eq!(
        extract_youtube_n_param(hls_url).as_deref(),
        Some("RAW_HLS_N")
    );

    let mp4_url = "https://rr1.googlevideo.com/videoplayback?itag=18&n=RAW_Q_N&mime=video%2Fmp4";
    assert_eq!(extract_youtube_n_param(mp4_url).as_deref(), Some("RAW_Q_N"));

    let mut n_map = HashMap::new();
    n_map.insert("RAW_HLS_N".to_string(), "SOLVED_HLS_N".to_string());
    n_map.insert("RAW_Q_N".to_string(), "SOLVED_Q_N".to_string());
    let mut sig_map = HashMap::new();
    sig_map.insert("ENC_SIG".to_string(), "DEC_SIG_123".to_string());

    let rewritten_hls = rewrite_youtube_url_challenges(hls_url, None, None, &n_map, &sig_map);
    assert!(rewritten_hls.contains("/n/SOLVED_HLS_N/"), "{rewritten_hls}");
    assert!(!rewritten_hls.contains("RAW_HLS_N"), "{rewritten_hls}");

    let rewritten_mp4 =
        rewrite_youtube_url_challenges(mp4_url, Some("ENC_SIG"), Some("sig"), &n_map, &sig_map);
    assert!(rewritten_mp4.contains("n=SOLVED_Q_N"), "{rewritten_mp4}");
    assert!(rewritten_mp4.contains("sig=DEC_SIG_123"), "{rewritten_mp4}");
    assert!(!rewritten_mp4.contains("RAW_Q_N"), "{rewritten_mp4}");

    // 验证 WEB_SAFARI HLS 清单优先原声流，跳过 AI 自动配音 (YT-EXT-AUDIO-CONTENT-ID) 与分离纯画轨 (AUDIO="")
    let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=2600000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"aud\"
https://manifest.googlevideo.com/hls/video_only_1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2600100,CODECS=\"mp4a.40.2,avc1.640028\",RESOLUTION=1920x1080,YT-EXT-AUDIO-CONTENT-ID=\"ar.10\"
https://manifest.googlevideo.com/hls/dubbed_ar_1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2600734,CODECS=\"mp4a.40.2,avc1.640028\",RESOLUTION=1920x1080
https://manifest.googlevideo.com/hls/original_1080/n/RAW_HLS_N/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1325904,CODECS=\"mp4a.40.2,avc1.64001F\",RESOLUTION=1280x720
https://manifest.googlevideo.com/hls/original_720/n/RAW_HLS_N/index.m3u8
";
    let parsed = parse_youtube_hls_master_variants(master, "https://manifest.googlevideo.com/master.m3u8");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].0, 1080);
    assert!(parsed[0].1.contains("original_1080"), "{}", parsed[0].1);
    assert_eq!(parsed[0].2, Some(2_600_734));
    assert_eq!(parsed[1].0, 720);
    assert!(parsed[1].1.contains("original_720"), "{}", parsed[1].1);
}

#[test]
fn discover_youtube_solver_endpoint_reads_android_bridge_json() {
    let paths = sandbox_paths("bridge_discover");
    assert!(discover_youtube_solver_endpoint(&paths).is_none());

    let bridge_file = paths.data_dir.join("android_yt_solver_bridge.json");
    std::fs::write(
        &bridge_file,
        r#"{"port":45678,"token":"deadbeef0123456789","engine":"android-webview-ejs-0.9.0"}"#,
    )
    .unwrap();
    let ep = discover_youtube_solver_endpoint(&paths).expect("should read valid bridge file");
    assert_eq!(ep.url, "http://127.0.0.1:45678/solve");
    assert_eq!(ep.token, "deadbeef0123456789");

    // 端口 0 或损坏 JSON 安全降级为 None
    std::fs::write(&bridge_file, r#"{"port":0,"token":"abc"}"#).unwrap();
    assert!(discover_youtube_solver_endpoint(&paths).is_none());

    let _ = std::fs::remove_dir_all(&paths.data_dir);
}

#[derive(Debug, Clone)]
struct HttpCaptured {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

async fn read_one_http_request(sock: &mut tokio::net::TcpStream) -> Option<HttpCaptured> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + 4 + content_len {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_slice = &buf[header_end + 4..(header_end + 4 + content_len).min(buf.len())];
    let body = String::from_utf8_lossy(body_slice).to_string();
    Some(HttpCaptured {
        method,
        path,
        headers,
        body,
    })
}

async fn write_http_response(
    sock: &mut tokio::net::TcpStream,
    status_line: &str,
    content_type: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

#[tokio::test]
async fn youtube_authenticated_loopback_resolves_1080p_hls_and_rewrites_n_via_solver() {
    let paths = sandbox_paths("auth_loopback");
    std::fs::write(&paths.video_cookies_file, MIXED_YT_AND_GOOGLE_COOKIES).unwrap();

    // 1. 启动本地回环 YouTube 服务
    let yt_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let yt_addr = yt_listener.local_addr().unwrap();
    let yt_base = format!("http://{yt_addr}");
    let yt_captured: Arc<StdMutex<Vec<HttpCaptured>>> = Arc::new(StdMutex::new(Vec::new()));
    let yt_cap_clone = yt_captured.clone();
    let yt_base_srv = yt_base.clone();

    let yt_server = tokio::spawn(async move {
        for _ in 0..6 {
            let Ok((mut sock, _)) = yt_listener.accept().await else {
                break;
            };
            let Some(req) = read_one_http_request(&mut sock).await else {
                continue;
            };
            yt_cap_clone.lock().unwrap().push(req.clone());

            if req.path.starts_with("/watch") {
                let html = r#"<html><script>ytcfg.set({"LOGGED_IN":true,"VISITOR_DATA":"vd_mock_1","SESSION_INDEX":"0","DELEGATED_SESSION_ID":"brand-123","jsUrl":"/s/player/pc008test/base.js"});</script></html>"#;
                write_http_response(&mut sock, "200 OK", "text/html; charset=utf-8", html).await;
            } else if req.path == "/s/player/pc008test/base.js" {
                let js = "var _yt_player={signatureTimestamp:20794};";
                write_http_response(&mut sock, "200 OK", "application/javascript", js).await;
            } else if req.path.starts_with("/youtubei/v1/player") {
                let payload = serde_json::json!({
                    "playabilityStatus": { "status": "OK" },
                    "videoDetails": {
                        "videoId": "yaLEGZuIIgE",
                        "title": "Stanford CS221 Lecture 1",
                        "author": "Stanford Online",
                        "lengthSeconds": "3600",
                        "thumbnail": { "thumbnails": [{ "url": "" }] }
                    },
                    "streamingData": {
                        "hlsManifestUrl": format!("{yt_base_srv}/hls/master.m3u8"),
                        "formats": [{
                            "itag": 18,
                            "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                            "width": 640,
                            "height": 360,
                            "contentLength": "72951642",
                            "audioTrack": { "audioIsDefault": false, "isAutoDubbed": true },
                            "url": format!("{yt_base_srv}/videoplayback?itag=18&n=RAW_N_008")
                        }]
                    }
                })
                .to_string();
                write_http_response(&mut sock, "200 OK", "application/json", &payload).await;
            } else if req.path == "/hls/master.m3u8" {
                let m3u8 = format!(
                    "#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=2600000,CODECS=\"mp4a.40.2,avc1.640028\",RESOLUTION=1920x1080,YT-EXT-AUDIO-CONTENT-ID=\"ar.10\"\n\
{yt_base_srv}/hls/1080_ar/n/RAW_N_008/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=2600734,CODECS=\"mp4a.40.2,avc1.640028\",RESOLUTION=1920x1080\n\
{yt_base_srv}/hls/1080_orig/n/RAW_N_008/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=1325904,CODECS=\"mp4a.40.2,avc1.64001F\",RESOLUTION=1280x720\n\
{yt_base_srv}/hls/720_orig/n/RAW_N_008/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=475116,CODECS=\"mp4a.40.2,avc1.4D401E\",RESOLUTION=640x360\n\
{yt_base_srv}/hls/360_orig/n/RAW_N_008/index.m3u8\n"
                );
                write_http_response(&mut sock, "200 OK", "application/vnd.apple.mpegurl", &m3u8)
                    .await;
            } else if req.path == "/hls/1080_orig/n/SOLVED_N_008/index.m3u8" {
                let media = format!("#EXTM3U\n#EXTINF:5.0,\n{yt_base_srv}/seg/0.ts\n");
                write_http_response(&mut sock, "200 OK", "application/vnd.apple.mpegurl", &media)
                    .await;
            } else {
                write_http_response(&mut sock, "403 Forbidden", "text/plain", "forbidden").await;
            }
        }
    });

    // 2. 启动本地回环 Android JS 挑战解算服务
    let solver_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let solver_addr = solver_listener.local_addr().unwrap();
    let solver_captured: Arc<StdMutex<Vec<HttpCaptured>>> = Arc::new(StdMutex::new(Vec::new()));
    let solver_cap_clone = solver_captured.clone();
    let bridge_token = "pc-bug-008-secret-bridge-token".to_string();
    let expected_tok = bridge_token.clone();

    let solver_server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = solver_listener.accept().await {
            if let Some(req) = read_one_http_request(&mut sock).await {
                solver_cap_clone.lock().unwrap().push(req.clone());
                let tok = req
                    .headers
                    .get("x-purecloud-bridge-token")
                    .map(String::as_str)
                    .unwrap_or("");
                if tok != expected_tok {
                    write_http_response(
                        &mut sock,
                        "403 Forbidden",
                        "application/json",
                        r#"{"ok":false,"error":"bad token"}"#,
                    )
                    .await;
                } else {
                    write_http_response(
                        &mut sock,
                        "200 OK",
                        "application/json",
                        r#"{"ok":true,"n":{"RAW_N_008":"SOLVED_N_008"},"sig":{}}"#,
                    )
                    .await;
                }
            }
        }
    });

    let opts = YoutubeResolveOptions {
        watch_base_url: yt_base.clone(),
        player_endpoint: format!("{yt_base}/youtubei/v1/player?prettyPrint=false"),
        solver: Some(YoutubeSolverEndpoint {
            url: format!("http://{solver_addr}/solve"),
            token: bridge_token.clone(),
        }),
        is_mobile: true,
    };

    let media = resolve_youtube_native_with_options(
        "https://youtu.be/yaLEGZuIIgE?si=sR27UjhU_z4fyMeM",
        &paths,
        &direct_proxy(),
        &opts,
    )
    .await
    .expect("Android 已登录 YouTube 应直接解析成功");

    assert_eq!(media.title, "Stanford CS221 Lecture 1");
    assert_eq!(media.uploader, "Stanford Online");
    assert_eq!(media.duration_secs, Some(3600.0));
    let heights: Vec<u32> = media.variants.iter().map(|v| v.height).collect();
    assert_eq!(heights, vec![1080, 720, 360], "应产出 1080P/720P/360P 三档原声流");

    // 1080P 流应为已重写 /n/SOLVED_N_008/ 的原声 HLS，且绝不选 ar.10 配音
    let top = &media.variants[0];
    let top_m3u8 = match &top.source {
        NativeStreamSource::HlsPlaylist { m3u8_url, .. } => m3u8_url.clone(),
        other => panic!("1080P 应为 HLS 流，实际为 {other:?}"),
    };
    assert!(top_m3u8.contains("1080_orig/n/SOLVED_N_008/"), "{top_m3u8}");
    assert!(!top_m3u8.contains("1080_ar"), "不得误选阿拉伯语配音流: {top_m3u8}");
    assert!(top.estimated_bytes.unwrap_or(0) > 1_000_000_000, "应依据带宽与时长估算体积");

    // 360P 应优先选择原声 HLS 而非自动配音的 itag 18 MP4
    assert!(
        matches!(&media.variants[2].source, NativeStreamSource::HlsPlaylist { m3u8_url, .. } if m3u8_url.contains("360_orig/n/SOLVED_N_008/")),
        "360P 应跳过自动配音 itag 18 并选择原声 360P HLS: {:?}",
        media.variants[2].source
    );

    // 验证用解算后的 1080P URL 实际请求服务器能拿到 HTTP 200
    let verify_resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(&top_m3u8)
        .send()
        .await
        .unwrap();
    assert_eq!(verify_resp.status().as_u16(), 200);
    assert!(verify_resp.text().await.unwrap().contains("/seg/0.ts"));

    // 验证真实请求流水
    yt_server.abort();
    solver_server.await.unwrap();

    let yt_reqs = yt_captured.lock().unwrap().clone();
    assert!(yt_reqs.len() >= 5, "应记录 /watch + base.js + player + master.m3u8 + solved m3u8");
    let watch_req = yt_reqs.iter().find(|r| r.path.starts_with("/watch")).unwrap();
    let watch_ck = watch_req.headers.get("cookie").expect("watch 请求必须携带 Cookie");
    assert!(watch_ck.contains("SAPISID=yt-real-sapisid"), "{watch_ck}");
    assert!(!watch_ck.contains("google-decoy"), "watch Cookie 不得混入 .google.com 脏值: {watch_ck}");

    let player_req = yt_reqs
        .iter()
        .find(|r| r.path.starts_with("/youtubei/v1/player"))
        .unwrap();
    let auth_hdr = player_req
        .headers
        .get("authorization")
        .expect("InnerTube 必须携带 SAPISIDHASH 鉴权头");
    assert!(auth_hdr.starts_with("SAPISIDHASH "), "{auth_hdr}");
    assert_eq!(
        player_req.headers.get("x-goog-authuser").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        player_req.headers.get("x-goog-pageid").map(String::as_str),
        Some("brand-123")
    );
    assert_eq!(
        player_req
            .headers
            .get("x-youtube-client-name")
            .map(String::as_str),
        Some("1")
    );
    let player_json: serde_json::Value = serde_json::from_str(&player_req.body).unwrap();
    assert_eq!(player_json["videoId"], "yaLEGZuIIgE");
    assert_eq!(
        player_json["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
        20794
    );

    let solver_reqs = solver_captured.lock().unwrap().clone();
    assert_eq!(solver_reqs.len(), 1);
    assert_eq!(solver_reqs[0].method, "POST");
    assert_eq!(solver_reqs[0].path, "/solve");
    assert_eq!(
        solver_reqs[0]
            .headers
            .get("x-purecloud-bridge-token")
            .map(String::as_str),
        Some(bridge_token.as_str())
    );
    let solver_json: serde_json::Value = serde_json::from_str(&solver_reqs[0].body).unwrap();
    assert_eq!(solver_json["n"], serde_json::json!(["RAW_N_008"]));
    assert!(
        solver_json["player_js"]
            .as_str()
            .unwrap_or("")
            .contains("signatureTimestamp:20794")
    );

    let _ = std::fs::remove_dir_all(&paths.data_dir);
}

#[tokio::test]
async fn youtube_mobile_with_solver_ready_guides_unauthenticated_and_expired_users_accurately() {
    // 启动统一返回 LOGIN_REQUIRED 的回环服务（支持 /watch 与 /youtubei/v1/player）
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let captured_paths: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let cap = captured_paths.clone();

    let server = tokio::spawn(async move {
        for _ in 0..20 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let Some(req) = read_one_http_request(&mut sock).await else {
                continue;
            };
            cap.lock().unwrap().push(req.path.clone());
            if req.path.starts_with("/watch") {
                let html = r#"<html><script>ytcfg.set({"LOGGED_IN":false,"jsUrl":"/s/player/expired/base.js"});</script></html>"#;
                write_http_response(&mut sock, "200 OK", "text/html", html).await;
            } else if req.path == "/s/player/expired/base.js" {
                write_http_response(
                    &mut sock,
                    "200 OK",
                    "application/javascript",
                    "var x={signatureTimestamp:20794};",
                )
                .await;
            } else {
                write_http_response(
                    &mut sock,
                    "200 OK",
                    "application/json",
                    r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot"}}"#,
                )
                .await;
            }
        }
    });

    let opts = YoutubeResolveOptions {
        watch_base_url: base.clone(),
        player_endpoint: format!("{base}/youtubei/v1/player?prettyPrint=false"),
        solver: Some(YoutubeSolverEndpoint {
            url: "http://127.0.0.1:1/solve".to_string(),
            token: "dummy".to_string(),
        }),
        is_mobile: true,
    };

    // 场景 1：尚未登录任何 YouTube 账号 → 应引导用户去登录，而不是说“重新登录也无效”
    let p_unauth = sandbox_paths("unauth_mobile");
    let err_unauth = resolve_youtube_native_with_options(
        "https://youtu.be/yaLEGZuIIgE",
        &p_unauth,
        &direct_proxy(),
        &opts,
    )
    .await
    .expect_err("未登录命中机器人闸门应返回错误");
    assert!(err_unauth.contains("授权与记录"), "{err_unauth}");
    assert!(err_unauth.contains("登录"), "{err_unauth}");
    assert!(!err_unauth.contains("重新登录也无效"), "{err_unauth}");

    // 场景 2：仅保存了 .google.com Cookie（未等跳回 YouTube 首页）→ 提醒进入首页后再同步
    let p_partial = sandbox_paths("partial_mobile");
    std::fs::write(
        &p_partial.video_cookies_file,
        "# Netscape HTTP Cookie File\n.google.com\tTRUE\t/\tTRUE\t1899999999\tSAPISID\tgoogle-only\n",
    )
    .unwrap();
    let err_partial = resolve_youtube_native_with_options(
        "https://youtu.be/yaLEGZuIIgE",
        &p_partial,
        &direct_proxy(),
        &opts,
    )
    .await
    .expect_err("不完整会话应返回引导错误");
    assert!(err_partial.contains("首页"), "{err_partial}");
    assert!(!err_partial.contains("重新登录也无效"), "{err_partial}");

    // 场景 3：已保存 .youtube.com Cookie 但已过期（LOGGED_IN=false + LOGIN_REQUIRED）→ 精准提示凭证过期需重新登录
    let p_expired = sandbox_paths("expired_mobile");
    std::fs::write(&p_expired.video_cookies_file, MIXED_YT_AND_GOOGLE_COOKIES).unwrap();
    let err_expired = resolve_youtube_native_with_options(
        "https://youtu.be/yaLEGZuIIgE",
        &p_expired,
        &direct_proxy(),
        &opts,
    )
    .await
    .expect_err("过期凭证应返回过期提示");
    assert!(err_expired.contains("已过期"), "{err_expired}");
    assert!(err_expired.contains("重新登录"), "{err_expired}");
    assert!(!err_expired.contains("重新登录也无效"), "{err_expired}");

    server.abort();
    let seen = captured_paths.lock().unwrap().clone();
    assert!(seen.iter().any(|p| p.starts_with("/watch")), "过期场景应访问 /watch 验证登录态: {seen:?}");
    assert!(
        seen.iter().filter(|p| p.starts_with("/youtubei/v1/player")).count() >= 12,
        "三组场景均应真实命中回环 InnerTube 接口: {}",
        seen.len()
    );

    let _ = std::fs::remove_dir_all(&p_unauth.data_dir);
    let _ = std::fs::remove_dir_all(&p_partial.data_dir);
    let _ = std::fs::remove_dir_all(&p_expired.data_dir);
}
