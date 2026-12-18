use super::{
    solve_youtube_js_challenges_via_bridge, youtube_mobile_guidance_when_solver_ready,
    CachedYoutubePlayer, YoutubeAuthAttemptError, YoutubeSolverEndpoint,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn startup_timeout_from_loopback_preserves_engine_error_without_relogin_prompt() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let response = json!({
        "ok": false,
        "error_code": "solver_initialization",
        "error": "初始化离线 WebView JS 沙盒超时",
    })
    .to_string();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut first_line = String::new();
        reader.read_line(&mut first_line).await.unwrap();
        let mut length = None;
        let mut token = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                } else if name.eq_ignore_ascii_case("x-purecloud-bridge-token") {
                    token = Some(value.trim().to_string());
                }
            }
        }
        let mut body = vec![0; length.expect("HTTP body length")];
        reader.read_exact(&mut body).await.unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        socket.write_all(http.as_bytes()).await.unwrap();
        (first_line, token, payload)
    });

    let solver = YoutubeSolverEndpoint {
        url: format!("http://{addr}/solve"),
        token: "isolated-test-bridge".to_string(),
    };
    let player = CachedYoutubePlayer {
        player_id: "isolated-local-startup-test".to_string(),
        player_js: "void 0;".to_string(),
        sts: None,
    };
    let error = solve_youtube_js_challenges_via_bridge(&solver, &player, &["fixture".into()], &[])
        .await
        .unwrap_err();
    let (line, token, payload) = server.await.unwrap();
    assert!(line.starts_with("POST /solve HTTP/1.1"));
    assert_eq!(token.as_deref(), Some("isolated-test-bridge"));
    assert_eq!(payload["player_id"], player.player_id);
    assert_eq!(payload["player_js"], player.player_js);
    assert_eq!(payload["n"], json!(["fixture"]));
    assert!(error.starts_with("本机 YouTube 解析引擎"));
    assert!(error.contains("初始化离线 WebView JS 沙盒超时"));

    let attempt = YoutubeAuthAttemptError {
        reason: error.clone(),
        cookie_expired: false,
    };
    let message =
        youtube_mobile_guidance_when_solver_ready("LOGIN_REQUIRED", true, true, Some(&attempt));
    assert_eq!(message, error);
    assert!(!message.contains("重新登录"));
    assert!(!message.contains("Cookie"));
}
