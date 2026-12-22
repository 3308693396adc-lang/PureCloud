use super::{
    cue_timestamp, download_caption_bytes, parse_subtitle_text, prepare_caption, CaptionFile,
    CaptionTrack, SUBTITLE_MAX_BYTES,
};
use reqwest::{Client, Url};
use std::collections::HashSet;

pub(crate) fn twitter_cdn(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| h.ends_with(".twimg.com"))
}

fn child(base: &Url, raw: &str) -> Option<Url> {
    let url = base.join(raw).ok()?;
    // A loopback base is only supplied by an injected transport in tests.
    (twitter_cdn(&url) || (base.host_str() == Some("127.0.0.1") && base.origin() == url.origin()))
        .then_some(url)
}

fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_once(key)?
        .1
        .strip_prefix('"')?
        .split_once('"')
        .map(|v| v.0)
}

async fn read(client: &Client, url: &Url) -> Result<String, String> {
    let data = download_caption_bytes(client, url, "https://x.com/").await?;
    String::from_utf8(data.to_vec()).map_err(|_| "无法识别字幕编码".into())
}

fn playlist(data: &str) -> bool {
    data.trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("#EXTM3U")
}

async fn save_track(
    client: &Client,
    url: &Url,
    language: &str,
    body: String,
) -> Result<CaptionFile, String> {
    if !playlist(&body) {
        return prepare_caption(language, body.into());
    }
    if body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("#EXT-X-KEY:"))
        .any(|attrs| !attrs.split(',').any(|a| a.trim() == "METHOD=NONE"))
    {
        return Err("来源字幕已加密，无法直接读取".into());
    }
    let mut bytes = body.len();
    let mut seen = HashSet::new();
    let mut output = String::from("WEBVTT\n\n");
    let mut timeline = 0.0;
    let mut range = None;
    let mut previous: Option<(Url, String, usize)> = None;
    let mut count = 0;
    for raw in body.lines().map(str::trim) {
        if let Some(value) = raw.strip_prefix("#EXT-X-BYTERANGE:") {
            range = Some(value.trim());
            continue;
        }
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        count += 1;
        if count > 512 {
            return Err("字幕分段过多".into());
        }
        let part = child(url, raw).ok_or("字幕分段地址无效")?;
        let text = if let Some(value) = range.take() {
            // Reuse the bounded WebVTT object for consecutive byte ranges.
            let (length, offset) = value
                .split_once('@')
                .map_or((value, None), |(n, o)| (n, Some(o)));
            let length = length.parse::<usize>().map_err(|_| "字幕分段长度无效")?;
            let start = match offset {
                Some(raw) => raw.parse::<usize>().map_err(|_| "字幕分段偏移无效")?,
                None => {
                    previous
                        .as_ref()
                        .filter(|(u, _, _)| u == &part)
                        .ok_or("字幕分段缺少偏移")?
                        .2
                }
            };
            let end = start.checked_add(length).ok_or("字幕分段越界")?;
            let data = match previous.take() {
                Some((u, data, _)) if u == part => data,
                _ => read(client, &part).await?,
            };
            let segment = data.get(start..end).ok_or("字幕分段越界")?.to_owned();
            previous = Some((part, data, end));
            segment
        } else {
            previous = None;
            read(client, &part).await?
        };
        bytes += text.len();
        if bytes > SUBTITLE_MAX_BYTES {
            return Err("字幕文件超过大小上限".into());
        }
        if !text.trim_start_matches('\u{feff}').starts_with("WEBVTT") {
            return Err("字幕分段格式异常".into());
        }
        if let Some(map) = text
            .lines()
            .take(6)
            .find_map(|line| line.strip_prefix("X-TIMESTAMP-MAP="))
        {
            let mut fields = map.split(',');
            let raw = fields
                .clone()
                .find_map(|s| s.trim().strip_prefix("MPEGTS:"))
                .and_then(|s| s.parse::<u64>().ok());
            let local = fields
                .find_map(|s| s.trim().strip_prefix("LOCAL:"))
                .and_then(crate::subtitle_translate::parse_timestamp);
            if let (Some(ticks), Some(offset)) = (raw, local) {
                timeline = ticks as f64 / 90000.0 - offset
            }
        }
        for cue in parse_subtitle_text(&text) {
            let start = ((cue.start + timeline) * 1000.0).round() as u64;
            let end = ((cue.end + timeline) * 1000.0).round() as u64;
            if end <= start || !seen.insert((start, end, cue.text.clone())) {
                continue;
            }
            output.push_str(&format!(
                "{} --> {}\n{}\n\n",
                cue_timestamp(start),
                cue_timestamp(end),
                cue.text
            ));
            if output.len() > SUBTITLE_MAX_BYTES {
                return Err("字幕文件超过大小上限".into());
            }
        }
    }
    prepare_caption(language, output.into())
}

pub(super) async fn download(
    client: &Client,
    direct: Vec<CaptionTrack>,
    masters: Vec<Url>,
) -> Result<Option<CaptionFile>, String> {
    let mut error = None;
    for track in direct.into_iter().take(8) {
        let Some(url) = track.url else { continue };
        let result = async {
            let body = read(client, &url).await?;
            save_track(client, &url, &track.language, body).await
        }
        .await;
        match result {
            Ok(file) => return Ok(Some(file)),
            Err(e) => error = Some(e),
        }
    }
    for master in masters.into_iter().take(3) {
        let body = match read(client, &master).await {
            Ok(body) => body,
            Err(e) => {
                error = Some(e);
                continue;
            }
        };
        if !playlist(&body) {
            error = Some("视频清单格式异常".into());
            continue;
        }
        for track in body
            .lines()
            .filter(|line| line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=SUBTITLES"))
            .take(8)
        {
            let Some(url) = attr(track, "URI=").and_then(|raw| child(&master, raw)) else {
                continue;
            };
            let lang = attr(track, "LANGUAGE=").unwrap_or("und");
            let result = async {
                let body = read(client, &url).await?;
                save_track(client, &url, lang, body).await
            }
            .await;
            match result {
                Ok(file) => return Ok(Some(file)),
                Err(e) => error = Some(e),
            }
        }
    }
    error.map_or(Ok(None), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn pc031_unencrypted_byte_ranges_share_one_download() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!(
            "http://{}/cc.m3u8",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let first = "WEBVTT\n\n00:00.000 --> 00:01.000\n你好\n\n";
        let second = "WEBVTT\n\n00:01.000 --> 00:02.000\nWorld\n";
        let body = format!("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXT-X-BYTERANGE:{}@0\nall.vtt\n#EXT-X-BYTERANGE:{}\nall.vtt", first.len(), second.len());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim_end(), "GET /all.vtt HTTP/1.1");
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}{second}",
                first.len() + second.len()
            );
            socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
        });
        let file = save_track(
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            "en",
            body,
        )
        .await
        .unwrap();
        server.await.unwrap();
        let cues = parse_subtitle_text(std::str::from_utf8(&file.data).unwrap());
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "你好");
        assert_eq!(cues[1].text, "World");
    }

    #[tokio::test]
    async fn test_pc_bug_020_x_master_loads_only_subtitles_and_merges_webvtt() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let master = Url::parse(&format!(
            "http://{}/master.m3u8",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = tokio::spawn(async move {
            let mut paths = vec![];
            for payload in [
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"audio.m3u8\"\n#EXT-X-MEDIA:TYPE=SUBTITLES,LANGUAGE=\"en\",URI=\"cc/list.m3u8\"\n",
                "#EXTM3U\n#EXTINF:2,\na.vtt\n#EXTINF:2,\nb.vtt\n#EXT-X-ENDLIST\n",
                "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nFirst\n",
                "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:180000\n\n00:00:00.000 --> 00:00:01.000\nSecond\n",
            ]{
                let(mut s,_)=listener.accept().await.unwrap();
                let mut reader=BufReader::new(&mut s).lines();
                let request=reader.next_line().await.unwrap().unwrap();
                paths.push(request.split_whitespace().nth(1).unwrap().to_string());
                while !reader.next_line().await.unwrap().unwrap().is_empty(){}
                s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",payload.len(),payload).as_bytes()).await.unwrap();
            }
            paths
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let file = download(&client, vec![], vec![master])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            server.await.unwrap(),
            ["/master.m3u8", "/cc/list.m3u8", "/cc/a.vtt", "/cc/b.vtt"]
        );
        assert_eq!(file.language, "en");
        assert_eq!(file.extension, "vtt");
        let text = std::str::from_utf8(&file.data).unwrap();
        assert!(text.contains("First") && text.contains("00:00:02.000 --> 00:00:03.000\nSecond"));
        assert!(download(&client, vec![], vec![]).await.unwrap().is_none());
        assert!(!twitter_cdn(
            &Url::parse("https://video.twimg.com.example.org/x").unwrap()
        ));
    }
}
