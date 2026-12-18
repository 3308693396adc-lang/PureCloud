//! PC-BUG-012 回归：链接解析清晰度体积估算两端不一致。
//!
//! 现象：同一 YouTube 链接（如 17:31 的 `O_zcc6Xl12g`），手机端显示 1080P 体积明显大于电脑端。
//! 根因：
//! - Android 原生引擎用 HLS `BANDWIDTH`（峰值码率）× 时长估算，系统性偏大；
//! - 桌面端只取 DASH 纯画轨 `filesize`，漏算音轨，且取同档位最大编码而非实际下载的 H.264 画轨。
//!
//! 修复后两端统一为「实际下载的 H.264 画轨体积 + 原声 m4a 音轨体积」。

use crate::mobile_video_engine::{
    estimate_youtube_hls_variant_bytes, parse_youtube_hls_master_variants,
    youtube_avc_video_sizes_by_bucket,
};
use crate::video_ingest::build_quality_options_from_formats;
use serde_json::json;

const MB: u64 = 1_000_000;

fn find_quality(opts: &[crate::video_ingest::VideoQualityOption], id: &str) -> Option<u64> {
    opts.iter().find(|q| q.id == id).and_then(|q| q.estimated_bytes)
}

#[test]
fn desktop_estimate_adds_audio_and_prefers_h264_track_actually_downloaded() {
    // 模拟 yt-dlp -J 输出：1080 同时有 VP9（更小）与 H.264 画轨，另有 m4a / opus 两条音轨与 360P 音画合一格式 18
    let formats = vec![
        json!({"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "filesize": 17 * MB}),
        json!({"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus", "filesize": 16 * MB}),
        json!({"format_id": "248", "ext": "webm", "vcodec": "vp9", "acodec": "none", "width": 1920, "height": 1080, "filesize": 300 * MB}),
        json!({"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "width": 1920, "height": 1080, "filesize": 430 * MB}),
        json!({"format_id": "136", "ext": "mp4", "vcodec": "avc1.4d401f", "acodec": "none", "width": 1280, "height": 720, "filesize_approx": 230.0e6}),
        json!({"format_id": "18", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2", "width": 640, "height": 360, "filesize": 43 * MB}),
        json!({"format_id": "134", "ext": "mp4", "vcodec": "avc1.4d401e", "acodec": "none", "width": 640, "height": 360, "filesize": 20 * MB}),
    ];
    let opts = build_quality_options_from_formats(&formats);

    // 1080P = H.264 画轨 430MB + m4a 音轨 17MB（而非旧逻辑的「最大纯画轨 430MB、无音轨」）
    assert_eq!(find_quality(&opts, "1080"), Some(447 * MB));
    // 720P 仅有 float 型 filesize_approx 也必须被识别并加上音轨
    assert_eq!(find_quality(&opts, "720"), Some(247 * MB));
    // 360P：格式 18 自带音轨不重复加音轨；与「134 画轨 + 音轨 = 37MB」相比取 H.264 最大者 43MB
    assert_eq!(find_quality(&opts, "360"), Some(43 * MB));
    // 最高画质取最高档位体积
    assert_eq!(find_quality(&opts, "best"), Some(447 * MB));
    let ids: Vec<&str> = opts.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids, vec!["best", "1080", "720", "360"]);
}

#[test]
fn desktop_estimate_falls_back_to_any_codec_when_no_h264_track() {
    let formats = vec![
        json!({"ext": "webm", "vcodec": "none", "acodec": "opus", "filesize": 10 * MB}),
        json!({"ext": "webm", "vcodec": "vp9", "acodec": "none", "width": 3840, "height": 2160, "filesize": 900 * MB}),
    ];
    let opts = build_quality_options_from_formats(&formats);
    // 无 m4a 时退回任意最佳音轨
    assert_eq!(find_quality(&opts, "2160"), Some(910 * MB));
}

#[test]
fn mobile_hls_estimate_uses_avc_content_length_plus_audio_not_peak_bandwidth() {
    let duration = 1051.0; // 17:31
    let adaptive = vec![
        json!({"itag": 137, "mimeType": "video/mp4; codecs=\"avc1.640028\"", "width": 1920, "height": 1080, "contentLength": "400000000"}),
        json!({"itag": 248, "mimeType": "video/webm; codecs=\"vp9\"", "width": 1920, "height": 1080, "contentLength": "280000000"}),
        json!({"itag": 136, "mimeType": "video/mp4; codecs=\"avc1.4d401f\"", "width": 1280, "height": 720, "averageBitrate": 1_600_000}),
        json!({"itag": 160, "mimeType": "video/mp4; codecs=\"avc1.4d400c\"", "width": 256, "height": 144, "contentLength": "5000000"}),
        json!({"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "contentLength": "17000000"}),
    ];
    let sizes = youtube_avc_video_sizes_by_bucket(&adaptive, Some(duration));
    assert_eq!(sizes.get(&1080).copied(), Some(400 * MB), "1080 只统计 avc1 画轨，忽略 VP9");
    assert_eq!(
        sizes.get(&720).copied(),
        Some((1_600_000f64 * duration / 8.0) as u64),
        "缺 contentLength 时按 averageBitrate × 时长"
    );
    assert!(!sizes.contains_key(&144), "短边 < 240 的档位不参与");

    // 真实 HLS 主清单样本：1080 子流峰值 BANDWIDTH=5,000,000
    let master = "#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=5000000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080\n\
https://manifest.example/hls/1080/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=2600000,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=1280x720\n\
https://manifest.example/hls/720/index.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4d401e,mp4a.40.2\",RESOLUTION=640x360\n\
https://manifest.example/hls/360/index.m3u8\n";
    let variants = parse_youtube_hls_master_variants(master, "https://manifest.example/hls/master.m3u8");
    assert_eq!(variants.len(), 3);
    let audio = Some(17 * MB);
    let mut estimates = std::collections::BTreeMap::new();
    for (bucket, _url, bw) in &variants {
        estimates.insert(
            *bucket,
            estimate_youtube_hls_variant_bytes(sizes.get(bucket).copied(), audio, *bw, Some(duration)),
        );
    }
    let peak_1080 = (5_000_000f64 * duration / 8.0) as u64; // ≈ 657 MB（旧逻辑显示值）
    assert_eq!(estimates[&1080], Some(417 * MB), "1080 = avc1 画轨 400MB + 原声音轨 17MB");
    assert!(estimates[&1080].unwrap() < peak_1080, "不得再用峰值码率高估体积");
    // 360 没有 avc1 adaptive 体积 -> 回退 BANDWIDTH × 时长兜底
    assert_eq!(estimates[&360], Some((900_000f64 * duration / 8.0) as u64));
}

#[test]
fn mobile_estimate_without_any_size_info_is_none() {
    assert_eq!(estimate_youtube_hls_variant_bytes(None, Some(MB), None, Some(10.0)), None);
    assert_eq!(estimate_youtube_hls_variant_bytes(None, None, Some(8_000_000), None), None);
    assert_eq!(estimate_youtube_hls_variant_bytes(Some(0), None, Some(8_000_000), Some(1.0)), Some(MB));
}

// ---------------------------------------------------------------------------------------------
// PC-BUG-012 回归：手机端「能解析但不能下载」（HLS 分片一律 HTTP 403）。
//
// 真实 YouTube 探针（`.tmp/pc-bug-012-repro/live_probe.py`）实测 googlevideo 行为：
// - 主清单按请求里的 n 原样回显进子流 URL；媒体清单按请求里的 n 原样回显进分片 URL；
// - 分片只有在 n「恰好被解算一次」时才返回 200；先解算主清单 n 再解算子流 n 会二次变换 → 403。
// 本测试用回环服务精确模拟上述回显语义，并断言整条链路 n 只送解算器一次、分片实际下载成功。
// ---------------------------------------------------------------------------------------------

mod hls_single_n_solve {
    use crate::config::ProxyMode;
    use crate::mobile_video_engine::{
        download_indexed_segment, fetch_hls_media_plan, resolve_youtube_native_with_options,
        NativeStreamSource, YoutubeResolveOptions, YoutubeSolverEndpoint,
    };
    use crate::paths::AppPaths;
    use crate::proxy::{ResolvedProxy, SystemProxyInfo};
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const RAW_N: &str = "RAWN012";
    const SEGMENT_BODY: &str = "PC012-SEGMENT-BYTES";

    fn solve_once(n: &str) -> String {
        format!("S{n}")
    }

    fn sandbox_paths() -> AppPaths {
        let dir = std::env::temp_dir().join(format!("pc_bug_012_hls_{}", rand::random::<u32>()));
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
            source_label: "pc-bug-012-test".to_string(),
            system_proxy: SystemProxyInfo::default(),
        }
    }

    const YT_COOKIES: &str = "# Netscape HTTP Cookie File\n\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\tSAPISID\tyt-sapisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-1PAPISID\tyt-1papisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-3PAPISID\tyt-3papisid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\tSID\tyt-sid\n\
.youtube.com\tTRUE\t/\tTRUE\t1899999999\t__Secure-3PSID\tyt-3psid\n";

    /// 读取一个 HTTP 请求，返回 (path, body)。
    async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        let header_end = loop {
            let n = sock.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let path = head.split_whitespace().nth(1)?.to_string();
        let content_len = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < header_end + 4 + content_len {
            let n = sock.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let end = (header_end + 4 + content_len).min(buf.len());
        let body = String::from_utf8_lossy(&buf[header_end + 4..end]).to_string();
        Some((path, body))
    }

    async fn respond(sock: &mut tokio::net::TcpStream, status: &str, ctype: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    }

    /// 取 `/<prefix>/n/<N>/...` 中的 N。
    fn path_n(path: &str) -> Option<String> {
        let mut segs = path.split('/');
        while let Some(s) = segs.next() {
            if s == "n" {
                return segs.next().map(|v| v.to_string());
            }
        }
        None
    }

    #[tokio::test]
    async fn android_hls_download_solves_n_exactly_once_so_segments_are_not_403() {
        let paths = sandbox_paths();
        std::fs::write(&paths.video_cookies_file, YT_COOKIES).unwrap();

        let yt_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let yt_base = format!("http://{}", yt_listener.local_addr().unwrap());
        let base_srv = yt_base.clone();
        let seg_requests: Arc<StdMutex<Vec<(String, u16)>>> = Arc::new(StdMutex::new(Vec::new()));
        let seg_log = seg_requests.clone();

        let yt_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = yt_listener.accept().await else {
                    break;
                };
                let Some((path, _)) = read_request(&mut sock).await else {
                    continue;
                };
                if path.starts_with("/watch") {
                    let html = r#"<html><script>ytcfg.set({"LOGGED_IN":true,"VISITOR_DATA":"vd_012","SESSION_INDEX":"0","jsUrl":"/s/player/pc012test/base.js"});</script></html>"#;
                    respond(&mut sock, "200 OK", "text/html; charset=utf-8", html).await;
                } else if path == "/s/player/pc012test/base.js" {
                    respond(&mut sock, "200 OK", "application/javascript", "var _yt_player={signatureTimestamp:20794};").await;
                } else if path.starts_with("/youtubei/v1/player") {
                    let payload = serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "videoDetails": {
                            "videoId": "O_zcc6Xl12g",
                            "title": "PC012 HLS",
                            "author": "PureCloud",
                            "lengthSeconds": "1051",
                            "thumbnail": { "thumbnails": [{ "url": "" }] }
                        },
                        "streamingData": {
                            "hlsManifestUrl": format!("{base_srv}/hls/master/n/{RAW_N}/master.m3u8")
                        }
                    })
                    .to_string();
                    respond(&mut sock, "200 OK", "application/json", &payload).await;
                } else if path.starts_with("/hls/master/") {
                    // googlevideo：主清单把请求里的 n 原样回显进子流 URL
                    let n = path_n(&path).unwrap_or_default();
                    let m3u8 = format!(
                        "#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=2600734,CODECS=\"mp4a.40.2,avc1.640028\",RESOLUTION=1920x1080\n\
{base_srv}/hls/v1080/n/{n}/index.m3u8\n"
                    );
                    respond(&mut sock, "200 OK", "application/vnd.apple.mpegurl", &m3u8).await;
                } else if path.starts_with("/hls/v1080/") {
                    // googlevideo：媒体清单总能拉取，并把请求里的 n 原样回显进分片 URL
                    let n = path_n(&path).unwrap_or_default();
                    let media = format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:5.0,\n{base_srv}/seg/n/{n}/0.ts\n#EXT-X-ENDLIST\n"
                    );
                    respond(&mut sock, "200 OK", "application/vnd.apple.mpegurl", &media).await;
                } else if path.starts_with("/seg/") {
                    // googlevideo：分片只接受「恰好解算一次」的 n
                    let n = path_n(&path).unwrap_or_default();
                    let ok = n == solve_once(RAW_N);
                    seg_log.lock().unwrap().push((n, if ok { 200 } else { 403 }));
                    if ok {
                        respond(&mut sock, "200 OK", "video/mp2t", SEGMENT_BODY).await;
                    } else {
                        respond(&mut sock, "403 Forbidden", "text/plain", "forbidden").await;
                    }
                } else {
                    respond(&mut sock, "403 Forbidden", "text/plain", "forbidden").await;
                }
            }
        });

        // 解算器：任意 n -> "S" + n；记录每次送解的 n
        let solver_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let solver_addr = solver_listener.local_addr().unwrap();
        let solved_inputs: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        let solved_log = solved_inputs.clone();
        let solver_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = solver_listener.accept().await else {
                    break;
                };
                let Some((_, body)) = read_request(&mut sock).await else {
                    continue;
                };
                let req: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let mut n_map = serde_json::Map::new();
                for n in req.get("n").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
                    if let Some(s) = n.as_str() {
                        solved_log.lock().unwrap().push(s.to_string());
                        n_map.insert(s.to_string(), serde_json::Value::String(solve_once(s)));
                    }
                }
                let resp = serde_json::json!({ "ok": true, "n": n_map, "sig": {} }).to_string();
                respond(&mut sock, "200 OK", "application/json", &resp).await;
            }
        });

        let opts = YoutubeResolveOptions {
            watch_base_url: yt_base.clone(),
            player_endpoint: format!("{yt_base}/youtubei/v1/player?prettyPrint=false"),
            solver: Some(YoutubeSolverEndpoint {
                url: format!("http://{solver_addr}/solve"),
                token: "pc-bug-012-token".to_string(),
            }),
            is_mobile: true,
        };

        let media = resolve_youtube_native_with_options(
            "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            &paths,
            &direct_proxy(),
            &opts,
        )
        .await
        .expect("回环 YouTube 应解析成功");

        let top = media.variants.first().expect("应至少有 1080P 一档");
        assert_eq!(top.height, 1080);
        let m3u8_url = match &top.source {
            NativeStreamSource::HlsPlaylist { m3u8_url, .. } => m3u8_url.clone(),
            other => panic!("1080P 应为 HLS 流，实际为 {other:?}"),
        };

        // 整条链路只把原始 n 送解一次；绝不把已解算值再送解算器
        let inputs = solved_inputs.lock().unwrap().clone();
        assert_eq!(inputs, vec![RAW_N.to_string()], "n 只能解算一次: {inputs:?}");
        assert!(
            m3u8_url.contains(&format!("/n/{}/", solve_once(RAW_N))),
            "子流应携带恰好解算一次的 n: {m3u8_url}"
        );

        // 按下载器真实链路拉取媒体清单与分片
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (plan, rewritten) =
            fetch_hls_media_plan(&client, &m3u8_url, "https://www.youtube.com/", None, 1080)
                .await
                .expect("媒体清单应可拉取");
        assert_eq!(plan.segments.len(), 1);
        let (idx, bytes) = download_indexed_segment(
            0,
            plan.segments.len(),
            client.clone(),
            plan.segments[0].clone(),
            "https://www.youtube.com/".to_string(),
            None,
            rewritten[0],
        )
        .await
        .expect("分片必须下载成功，不得 HTTP 403");
        assert_eq!(idx, 0);
        assert_eq!(&bytes[..], SEGMENT_BODY.as_bytes());
        assert!(
            seg_requests.lock().unwrap().iter().all(|(_, st)| *st == 200),
            "不得出现 403 分片请求: {:?}",
            seg_requests.lock().unwrap()
        );

        yt_server.abort();
        solver_server.abort();
        let _ = std::fs::remove_dir_all(&paths.data_dir);
    }
}
