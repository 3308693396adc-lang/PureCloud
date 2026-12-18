use crate::config::{CloudGlassConfig, ProxyMode};
use crate::mobile_video_engine::inspect_video_native;
use crate::openlist::OpenListManager;
use crate::paths::AppPaths;
use crate::proxy::resolve_effective_proxy;
use crate::transfer::{TransferEngine, TransferTaskItem, TransferTaskState, VideoIngestStage};
use crate::video_captions::{self, bilibili_caption_tracks, download_caption_tracks};
use crate::video_ingest::{submit_video_ingest_job, SubmitVideoIngestInput};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify};

const VIDEO: &[u8] = b"\x00\x00\x00\x18ftypmp42fixture-video-bytes";
const CAPTION: &[u8] = b"WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nFixture caption\n";
const VIDEO_PATH: &str = "/quark/课程/Lecture (1).mp4";
const CAPTION_PATH: &str = "/quark/课程/字幕/Lecture (1).en.vtt";

struct Request {
    method: String,
    route: String,
    headers: HashMap<String, String>,
    payload: Vec<u8>,
}

impl Request {
    async fn read(socket: &mut TcpStream) -> Self {
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let mut request_line = line.split_whitespace();
        let method = request_line.next().unwrap().to_owned();
        let route = request_line.next().unwrap().to_owned();
        let mut headers = HashMap::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
        let length = headers
            .get("content-length")
            .map_or(0, |value| value.parse().unwrap());
        let mut payload = vec![0; length];
        reader.read_exact(&mut payload).await.unwrap();
        Self {
            method,
            route,
            headers,
            payload,
        }
    }
}

#[derive(Default)]
struct ServerState {
    trace: Vec<(Request, u16)>,
    created: bool,
    first_subtitle_list: bool,
    files: HashMap<String, usize>,
}

async fn respond(
    mut socket: TcpStream,
    state: Arc<Mutex<ServerState>>,
    allow_video_ack: Arc<Notify>,
    allow_caption: Arc<Notify>,
    captions_available: bool,
) {
    let request = Request::read(&mut socket).await;
    let input: Value = serde_json::from_slice(&request.payload).unwrap_or_default();
    let path = input["path"].as_str().unwrap_or("");
    let mut state = state.lock().await;
    let mut wait = None;
    let mut raw = None;
    let (status, response) = match (request.route.as_str(), path) {
        ("/api/public/settings", _) => (200, json!({"code":200,"data":{"version":"fixture"}})),
        ("/api/public/init_status", _) => (200, json!({"code":200,"data":{"initialized":true}})),
        ("/api/admin/storage/list", _) => (200, json!({"code":200,"data":{"content":[]}})),
        ("/watch", _) => {
            raw = Some(b"<html><title>Lecture</title><video src='/fixture.mp4'><track kind='captions' srclang='en' src='/fixture.vtt'></video></html>".as_slice());
            (200, Value::Null)
        }
        ("/fixture.mp4", _) => {
            raw = Some(VIDEO);
            (200, Value::Null)
        }
        ("/fixture.vtt", _) => {
            wait = Some(&allow_caption);
            raw = Some(if captions_available {
                CAPTION
            } else {
                b"WEBVTT\n\n"
            });
            (200, Value::Null)
        }
        ("/api/fs/list", "/quark") => (
            200,
            json!({"code":200,"data":{"content":[{"name":"课程","is_dir":true}]}}),
        ),
        ("/api/fs/list", "/quark/课程") => {
            let mut files = vec![json!({"name":"Lecture.mp4","is_dir":false})];
            if state.created {
                files.push(json!({"name":"字幕","is_dir":true}));
            }
            (200, json!({"code":200,"data":{"content":files}}))
        }
        ("/api/fs/mkdir", "/quark/课程/字幕") => {
            state.created = true;
            (200, json!({"code":200}))
        }
        ("/api/fs/list", "/quark/课程/字幕") if !state.created || !state.first_subtitle_list => {
            state.first_subtitle_list = state.created;
            (404, json!({"code":404,"message":"object not found"}))
        }
        ("/api/fs/list", "/quark/课程/字幕") => {
            (200, json!({"code":200,"data":{"content":[]}}))
        }
        ("/api/fs/put", _) => {
            let video_header = format!("/{}", crate::fs_ops::encode_cloud_path_for_url(VIDEO_PATH));
            let subtitle_header = format!(
                "/{}",
                crate::fs_ops::encode_cloud_path_for_url(CAPTION_PATH)
            );
            let target = match request.headers["file-path"].as_str() {
                value if value == video_header => {
                    wait = Some(&allow_video_ack);
                    VIDEO_PATH
                }
                value if value == subtitle_header => CAPTION_PATH,
                value => panic!("意外的写入目标：{value}"),
            };
            state.files.insert(target.to_owned(), request.payload.len());
            (200, json!({"code":200}))
        }
        ("/api/fs/get", _) if state.files.contains_key(path) => {
            (200, json!({"code":200,"data":{"size":state.files[path]}}))
        }
        _ => (404, json!({"code":404,"message":"fixture route missing"})),
    };
    let head_only = request.method == "HEAD";
    state.trace.push((request, status));
    drop(state);
    if let Some(wait) = wait {
        wait.notified().await;
    }
    let bytes = raw.map_or_else(|| response.to_string().into_bytes(), <[u8]>::to_vec);
    let headers = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    if !head_only {
        socket.write_all(&bytes).await.unwrap();
    }
}

async fn wait_for_task(
    engine: &TransferEngine,
    condition: impl Fn(&TransferTaskItem) -> bool,
) -> TransferTaskItem {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let snapshot = engine.snapshot().await;
            if let Some(task) = snapshot.tasks.into_iter().next() {
                assert_ne!(task.state, TransferTaskState::Failed, "{:?}", task.error);
                if condition(&task) {
                    return task;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("入盘队列未到达预期阶段")
}

async fn run_ingest(
    save_subtitles: bool,
    captions_available: bool,
) -> (TransferTaskItem, Vec<(Request, u16)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let page = format!("http://{addr}/watch");
    let state = Arc::new(Mutex::new(ServerState::default()));
    let video_ack = Arc::new(Notify::new());
    let caption_ack = Arc::new(Notify::new());
    let task_state = state.clone();
    let task_video = video_ack.clone();
    let task_caption = caption_ack.clone();
    let server = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((socket, _)) = listener.accept().await {
            connections.spawn(respond(
                socket,
                task_state.clone(),
                task_video.clone(),
                task_caption.clone(),
                captions_available,
            ));
        }
    });

    let root = std::env::temp_dir().join(format!("pc-bug-015-{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let paths = AppPaths {
        data_dir: root.clone(),
        bin_dir: root.join("bin"),
        temp_dir: root.join("temp"),
        webview_dir: root.join("webview"),
        config_file: root.join("config.json"),
        bridge_config_file: root.join("bridge.json"),
        video_cookies_file: root.join("test_cookies.txt"),
        release_dir: root.clone(),
    };
    let config = CloudGlassConfig {
        proxy_mode: ProxyMode::Direct,
        preferred_port: addr.port(),
        cached_admin_token: "fixture-session".into(),
        ..CloudGlassConfig::default()
    };
    let proxy = resolve_effective_proxy(&config);
    let parsed = inspect_video_native(&page, false, &paths, &proxy)
        .await
        .unwrap();
    assert_eq!(parsed.title, "Lecture");
    let mut manager = OpenListManager::new(paths, config, proxy);
    assert!(manager.probe_and_sync_health().await);
    let engine = Arc::new(TransferEngine::new(Arc::new(Mutex::new(manager)), 1));
    let input: SubmitVideoIngestInput = serde_json::from_value(json!({
        "url": page, "target_dir": "/quark/课程", "title_hint": "Lecture", "spec": "hd_video_mp4",
        "quality_id": "best", "save_subtitles": save_subtitles,
    }))
    .unwrap();
    let (id, _) = submit_video_ingest_job(None, &engine, input).await.unwrap();
    let pending = wait_for_task(&engine, |task| task.state == TransferTaskState::Verifying).await;
    assert_eq!(
        pending.video_ingest_stage,
        Some(VideoIngestStage::Uploading)
    );
    assert_eq!(pending.transferred_bytes, VIDEO.len() as u64);
    assert!(!pending.verified);
    video_ack.notify_one();
    if save_subtitles {
        let fetching = wait_for_task(&engine, |task| {
            task.video_ingest_stage == Some(VideoIngestStage::DownloadingSubtitles)
        })
        .await;
        assert!(fetching.verified);
        assert_eq!(fetching.dst_full_path, VIDEO_PATH);
        caption_ack.notify_one();
    }
    let completed = wait_for_task(&engine, |task| task.state == TransferTaskState::Completed).await;
    assert_eq!(completed.id, id);
    assert_eq!(completed.dst_full_path, VIDEO_PATH);
    assert_eq!(completed.total_bytes, VIDEO.len() as u64);
    server.abort();
    let trace = std::mem::take(&mut state.lock().await.trace);
    let _ = std::fs::remove_dir(&root);
    (completed, trace)
}

#[tokio::test]
async fn background_ingest_waits_for_cloud_and_saves_valid_caption_after_directory_propagates() {
    let (completed, trace) = run_ingest(true, true).await;
    let parsed_path = |request: &Request| {
        serde_json::from_slice::<Value>(&request.payload)
            .ok()
            .and_then(|json| json["path"].as_str().map(str::to_owned))
    };
    let mkdir = trace
        .iter()
        .position(|(req, status)| {
            req.route == "/api/fs/mkdir"
                && *status == 200
                && parsed_path(req).as_deref() == Some("/quark/课程/字幕")
        })
        .unwrap();
    assert!(trace[mkdir + 1..]
        .iter()
        .any(|(req, status)| req.route == "/api/fs/list"
            && *status == 404
            && parsed_path(req).as_deref() == Some("/quark/课程/字幕")));
    let video_ack = trace
        .iter()
        .position(|(req, status)| {
            req.route == "/api/fs/get"
                && *status == 200
                && parsed_path(req).as_deref() == Some(VIDEO_PATH)
        })
        .unwrap();
    assert!(video_ack < mkdir);
    assert!(trace.iter().any(|(req, status)| req.route == "/fixture.vtt"
        && *status == 200
        && req.headers["referer"].ends_with("/watch")));
    assert!(trace.iter().any(|(req, status)| req.route == "/api/fs/put"
        && *status == 200
        && req.headers["authorization"] == "fixture-session"
        && req.payload == CAPTION));
    assert!(trace.iter().any(|(req, status)| req.route == "/api/fs/get"
        && *status == 200
        && parsed_path(req).as_deref() == Some(CAPTION_PATH)));
    assert_eq!(
        completed.video_ingest_stage,
        Some(VideoIngestStage::SavingSubtitles)
    );
    assert_eq!(completed.sub_files_done, 2);
    assert_eq!(completed.video_subtitle_notice, None);
}

#[tokio::test]
async fn disabled_captions_have_no_requests_and_empty_captions_have_no_cloud_artifact() {
    for (enabled, available) in [(false, true), (true, false)] {
        let (completed, trace) = run_ingest(enabled, available).await;
        assert!(trace.iter().any(|(req, status)| req.route == "/api/fs/put"
            && *status == 200
            && req.payload == VIDEO));
        assert_eq!(
            trace
                .iter()
                .filter(|(req, status)| req.route == "/fixture.vtt" && *status == 200)
                .count(),
            usize::from(enabled)
        );
        assert!(!trace.iter().any(|(req, _)| req.route == "/api/fs/mkdir"));
        assert_eq!(completed.sub_files_done, 1);
        assert_eq!(completed.video_subtitle_notice.is_some(), enabled);
    }
}

#[tokio::test]
async fn platform_caption_metadata_selects_real_text_tracks() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut result = Vec::new();
        for reply in [
            r#"{"code":0,"data":{"subtitle":{"subtitles":[{"lan":"zh-CN","subtitle_url":"/cad"}]}}}"#,
            r#"{"body":[{"from":1.25,"to":2.5,"content":"测试字幕"}]}"#,
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            result.push(Request::read(&mut socket).await);
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
        result
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let tracks = bilibili_caption_tracks(
        &client,
        Url::parse(&format!("{base}/tracks")).unwrap(),
        "BVfixture",
        90210,
    )
    .await
    .unwrap();
    let caption = download_caption_tracks(&client, &base, tracks)
        .await
        .unwrap()
        .unwrap();
    let requests = server.await.unwrap();
    assert_eq!(requests[0].route, "/tracks?bvid=BVfixture&cid=90210");
    assert_eq!(requests[0].headers["referer"], "https://www.bilibili.com/");
    assert_eq!(requests[1].route, "/cad");
    assert_eq!(caption.language, "zh-CN");
    assert!(std::str::from_utf8(&caption.data)
        .unwrap()
        .contains("00:00:01.250 --> 00:00:02.500\n测试字幕"));

    let ph =
        video_captions::pornhub_caption_tracks(&json!({"closedCaptionsFile":"/en.srt"}), &base);
    assert_eq!(ph[0].url.as_ref().unwrap().path(), "/en.srt");
    let dy = video_captions::douyin_caption_tracks(
        &json!({
            "video": {"subtitleInfos": [{"LanguageCodeName":"zh-CN","Url":"/zh.vtt"}]},
            "interaction_stickers":[{"auto_video_caption_info":{"auto_captions":[{"language":"zh", "url":{"url_list":["/auto.json"]}}]}}],
        }),
        &base,
    );
    assert_eq!(
        dy.iter()
            .filter_map(|track| track.url.as_ref().map(Url::path))
            .collect::<Vec<_>>(),
        ["/zh.vtt", "/auto.json"]
    );
    let media = json!({"video":{"subtitles": {
        "en-US":[{"url":"/translation.srt"}], "source":[{"language":"zh-CN","url":"/original.srt"}]
    }}});
    let xhs = video_captions::xiaohongshu_caption_tracks(
        &json!({"video":{"mediaV2":media.to_string()}}),
        &base,
    );
    assert_eq!(xhs[0].url.as_ref().unwrap().path(), "/original.srt");
}

#[test]
fn older_ingest_requests_keep_caption_default_and_audio_ignores_it() {
    let mut input = json!({"url":"https://example.com/watch", "target_dir":"/quark", "spec":"hd_video_mp4", "quality_id":"best"});
    assert!(
        serde_json::from_value::<SubmitVideoIngestInput>(input.clone())
            .unwrap()
            .wants_subtitles()
    );
    input["spec"] = json!("audio_m4a");
    assert!(!serde_json::from_value::<SubmitVideoIngestInput>(input)
        .unwrap()
        .wants_subtitles());
}
