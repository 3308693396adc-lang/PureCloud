//! 视频字幕：SRT / WebVTT / ASS / SSA 解析、旁挂字幕发现和中英互译。
//!
//! - 解析器兼容 YouTube 自动字幕的「滚动重复行 + 卡拉 OK 逐词时间戳」格式，自动去重；
//! - 仅当所选语言缺失时，按播放进度请求译文。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

pub const SUBTITLE_EXTS: [&str; 2] = ["vtt", "srt"];
/// 单个字幕文件最大读取字节数（2 小时课程的自动字幕约 1~2MB）
pub const SUBTITLE_MAX_BYTES: usize = 6 * 1024 * 1024;

pub(crate) fn decode_subtitle_bytes(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode_without_bom_handling(&bytes[bom_len..]).0;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => encoding_rs::GB18030.decode_without_bom_handling(bytes).0,
    }
}

pub(crate) fn parse_timestamp(raw: &str) -> Option<f64> {
    let t = raw.trim().replace(',', ".");
    let t = t.split_whitespace().next()?;
    let parts: Vec<&str> = t.split(':').collect();
    let (h, m, s) = match parts.len() {
        3 => (
            parts[0].parse::<f64>().ok()?,
            parts[1].parse::<f64>().ok()?,
            parts[2].parse::<f64>().ok()?,
        ),
        2 => (
            0.0,
            parts[0].parse::<f64>().ok()?,
            parts[1].parse::<f64>().ok()?,
        ),
        _ => return None,
    };
    if !(h.is_finite() && m.is_finite() && s.is_finite()) || h < 0.0 || m < 0.0 || s < 0.0 {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + s)
}

fn strip_markup(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_angle = false;
    let mut in_brace = false;
    for ch in line.chars() {
        match ch {
            '<' if !in_brace => in_angle = true,
            '>' if in_angle => in_angle = false,
            '{' if !in_angle => in_brace = true,
            '}' if in_brace => in_brace = false,
            _ if !in_angle && !in_brace => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 解析 SRT / WebVTT 字幕文本，返回按开始时间排序、已去除 YouTube 滚动重复行的字幕条目。
pub fn parse_subtitle_text(raw: &str) -> Vec<SubtitleCue> {
    let normalized = raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if normalized.lines().any(|line| line.trim() == "[Events]") {
        let mut cues = Vec::new();
        for line in normalized.lines() {
            let Some(row) = line.trim().strip_prefix("Dialogue:") else {
                continue;
            };
            let parts: Vec<_> = row.splitn(10, ',').collect();
            if parts.len() != 10 {
                continue;
            }
            let (Some(start), Some(end)) = (parse_timestamp(parts[1]), parse_timestamp(parts[2]))
            else {
                continue;
            };
            let text = parts[9]
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " ")
                .lines()
                .map(strip_markup)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if end > start && !text.is_empty() {
                cues.push(SubtitleCue { start, end, text });
            }
        }
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        return cues;
    }
    let rolling = normalized.starts_with("WEBVTT")
        && normalized.split('<').skip(1).any(|part| {
            part.split_once('>').is_some_and(|(tag, _)| {
                tag.contains(':') && tag.contains('.') && parse_timestamp(tag).is_some()
            })
        });
    let mut cues: Vec<SubtitleCue> = Vec::new();
    let mut prev_lines: Vec<String> = Vec::new();

    for block in normalized.split("\n\n") {
        if block.trim_start().starts_with("NOTE ") {
            continue;
        }
        let lines: Vec<&str> = block.lines().collect();
        let Some(time_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let mut halves = lines[time_idx].splitn(2, "-->");
        let (Some(a), Some(b)) = (halves.next(), halves.next()) else {
            continue;
        };
        let (Some(start), Some(end)) = (parse_timestamp(a), parse_timestamp(b)) else {
            continue;
        };
        let text_lines: Vec<String> = lines[time_idx + 1..]
            .iter()
            .map(|l| strip_markup(l))
            .filter(|l| !l.is_empty())
            .collect();
        if text_lines.is_empty() {
            continue;
        }
        // YouTube 自动字幕：每条会先重复上一条的末行再追加新行，只保留真正新增的行
        let continuous = rolling && cues.last().is_some_and(|last| start <= last.end + 0.15);
        let first_new_line = if continuous {
            text_lines
                .iter()
                .take_while(|line| prev_lines.contains(line))
                .count()
        } else {
            0
        };
        let text = text_lines[first_new_line..].join("\n");
        prev_lines = text_lines;
        if text.is_empty() {
            if let Some(last) = cues.last_mut() {
                last.end = last.end.max(end);
            }
            continue;
        }
        if end <= start || (rolling && end - start < 0.05) {
            continue;
        }
        cues.push(SubtitleCue {
            start,
            end: end.max(start),
            text,
        });
    }
    cues.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    cues
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

const SUBTITLE_FOLDER: &str = "字幕";

pub(crate) fn subtitle_directory(video_dir: &str) -> String {
    crate::fs_ops::join_cloud_path(video_dir, SUBTITLE_FOLDER)
}

/// 在同目录文件名列表中找出视频的旁挂字幕：`<视频名>.vtt|srt` 或 `<视频名>.<语言>.vtt|srt`。
/// 返回 (文件名, 语言段)，英文 / 无语言段优先。
pub fn find_sidecar_subtitle_names(
    video_name: &str,
    sibling_names: &[String],
) -> Vec<(String, String)> {
    let (video_stem, _) = split_stem_ext(video_name);
    let stem_lower = video_stem.to_lowercase();
    if stem_lower.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(String, String)> = Vec::new();
    for name in sibling_names {
        let (stem, ext) = split_stem_ext(name);
        if !["ass", "ssa"]
            .iter()
            .chain(&SUBTITLE_EXTS)
            .any(|e| ext.eq_ignore_ascii_case(e))
        {
            continue;
        }
        let lower = stem.to_lowercase();
        let Some(rest) = lower.strip_prefix(&stem_lower) else {
            continue;
        };
        let lang = rest.trim_matches([
            ' ', '.', '-', '_', '[', ']', '(', ')', '【', '】', '（', '）',
        ]);
        if !rest.is_empty() {
            static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(concat!(
                    r"^(?:en|eng|english|zh|zho|chi|chs|cht|cn|zhcn|zheng|chinese|bilingual|",
                    r"(?:双语|中英双语|中英文|中英|英中|中文|英文|简中|繁中|简英|繁英|简体中文?|繁体中文?|简体|繁体)(?:字幕)?)",
                    r"(?:[ ._+\-\[\]()]+[a-z0-9]+)*$"
                )).expect("subtitle language tags")
            });
            let code = lang.split(['.', '-', '_']).next().unwrap_or("");
            let language_code = rest.starts_with('.')
                && (2..=3).contains(&code.len())
                && code.bytes().all(|b| b.is_ascii_alphabetic())
                && !lang.contains(' ');
            if lang.is_empty()
                || lang.len() > 64
                || (!language_code && !TAG.is_match(lang))
                || (rest == lang && lang.is_ascii())
            {
                continue;
            }
        }
        let lang = lang.to_string();
        found.push((name.clone(), lang));
    }
    let rank = |lang: &str| -> u8 {
        if lang.starts_with("en") || lang.starts_with("英文") {
            0
        } else if lang.is_empty() {
            1
        } else if lang.starts_with("zh") || lang.starts_with("ch") || !lang.is_ascii() {
            2
        } else {
            3
        }
    };
    found.sort_by(|a, b| rank(&a.1).cmp(&rank(&b.1)).then_with(|| a.0.cmp(&b.0)));
    found
}

pub(crate) async fn load_video_subtitles(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    video_path: &str,
    gateway: Option<&crate::media_gateway::MediaGateway>,
) -> Result<Vec<Vec<SubtitleCue>>, String> {
    use crate::fs_ops::{
        join_cloud_path, list_directory, normalize_cloud_path, read_file_bytes_limited,
    };

    let path = normalize_cloud_path(video_path);
    let Some((video_dir, video_name)) = path.rsplit_once('/').filter(|(_, name)| !name.is_empty())
    else {
        return Ok(Vec::new());
    };

    let dedicated_dir = subtitle_directory(video_dir);
    let mut dedicated_dir_unavailable = false;
    let mut read_failed = false;
    let mut invalid = false;
    let mut tracks = Vec::new();
    let mut languages = [false; 2];
    for dir in [dedicated_dir.as_str(), video_dir] {
        let listing = match list_directory(client, base_url, token, dir, true).await {
            Ok(listing) => listing,
            Err(_) if dir == dedicated_dir => {
                dedicated_dir_unavailable = true;
                continue;
            }
            Err(_) if !tracks.is_empty() => break,
            Err(err) => return Err(err),
        };

        if dedicated_dir_unavailable
            && listing
                .items
                .iter()
                .any(|file| file.is_dir && file.name == SUBTITLE_FOLDER)
        {
            read_failed = true;
        }
        let names = listing
            .items
            .into_iter()
            .filter(|file| !file.is_dir)
            .map(|file| file.name)
            .collect::<Vec<_>>();

        let mut candidates = find_sidecar_subtitle_names(video_name, &names);
        // Keep the other language reachable even with many regional variants.
        let mut attempts = 0;
        while !candidates.is_empty() && attempts < 12 {
            let index =
                candidates
                    .iter()
                    .position(|(_, tag)| match tag.split(['.', '-', '_']).next() {
                        Some("en" | "eng" | "english") => !languages[0],
                        Some("zh" | "chs" | "cht" | "cn") => !languages[1],
                        _ => true,
                    });
            let Some(index) = index else { break };
            let (name, _) = candidates.remove(index);
            attempts += 1;
            let path = join_cloud_path(dir, &name);
            let via_gateway = match gateway {
                Some(gateway) => gateway
                    .read_file_bytes_limited(&path, SUBTITLE_MAX_BYTES)
                    .await
                    .ok(),
                None => None,
            };
            let bytes = match via_gateway {
                Some(bytes) => bytes,
                None => match read_file_bytes_limited(
                    client,
                    base_url,
                    token,
                    &path,
                    SUBTITLE_MAX_BYTES,
                )
                .await
                {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        read_failed = true;
                        continue;
                    }
                },
            };
            let cues = parse_subtitle_text(&decode_subtitle_bytes(&bytes));
            if cues.is_empty() {
                invalid = true;
                continue;
            }
            let mut present = [false; 2];
            for line in cues.iter().take(100).flat_map(|cue| cue.text.lines()) {
                if line.contains(['\u{3002}', '\u{ff0c}'])
                    || line.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
                {
                    present[1] = true;
                } else if line.bytes().any(|b| b.is_ascii_alphabetic()) {
                    present[0] = true;
                }
            }
            if tracks.is_empty() || (present[0] && !languages[0]) || (present[1] && !languages[1]) {
                languages[0] |= present[0];
                languages[1] |= present[1];
                tracks.push(cues);
            }
            if languages == [true, true] {
                return Ok(tracks);
            }
        }
    }

    if !tracks.is_empty() {
        return Ok(tracks);
    }
    if invalid {
        return Err("字幕文件没有有效时间轴".into());
    }
    if read_failed {
        return Err("无法读取字幕文件".into());
    }
    Ok(Vec::new())
}

// ------------------------------------------------------------------------------------------
// 实时翻译
// ------------------------------------------------------------------------------------------

const GOOGLE_TRANSLATE_URL: &str = "https://translate.googleapis.com/translate_a/t";
const MAX_BATCH_ITEMS: usize = 24;
const MAX_BATCH_CHARS: usize = 4500;

fn build_client(proxy: Option<&str>, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(timeout)
        .timeout(timeout);
    if let Some(proxy) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| "字幕代理配置无效")?);
    }
    builder.build().map_err(|_| "无法创建字幕网络客户端".into())
}

async fn translate_batch(
    client: &reqwest::Client,
    url: &str,
    texts: &[String],
    target: &str,
) -> Result<Vec<String>, String> {
    let form: Vec<_> = texts.iter().map(|text| ("q", text.as_str())).collect();
    let resp = client
        .post(url)
        .query(&[
            ("client", "gtx"),
            ("sl", if target == "en" { "zh-CN" } else { "auto" }),
            ("tl", target),
        ])
        .form(&form)
        .send()
        .await
        .map_err(|_| "无法连接字幕翻译服务")?;
    if !resp.status().is_success() {
        return Err(format!("字幕翻译服务返回 HTTP {}", resp.status()));
    }
    let value: Value = resp.json().await.map_err(|_| "无法读取字幕译文")?;
    parse_google_response(&value, texts.len())
}

fn parse_google_response(value: &Value, expected: usize) -> Result<Vec<String>, String> {
    let items = value.as_array().ok_or("字幕译文格式异常")?;
    let translations: Option<Vec<_>> =
        if expected == 1 && items.first().is_some_and(Value::is_string) {
            items
                .first()
                .and_then(Value::as_str)
                .map(|text| vec![text.to_string()])
        } else {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .or_else(|| item.get(0)?.as_str())
                        .map(str::to_owned)
                })
                .collect()
        };
    translations
        .filter(|items| items.len() == expected && items.iter().all(|item| !item.trim().is_empty()))
        .ok_or_else(|| "字幕译文条数或内容异常".into())
}

pub async fn translate_texts(
    texts: &[String],
    proxy: Option<&str>,
    target: &str,
) -> Result<Vec<String>, String> {
    if !matches!(target, "en" | "zh-CN") {
        return Err("字幕目标语言无效".into());
    }
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if texts.len() > MAX_BATCH_ITEMS
        || texts.iter().any(|text| text.trim().is_empty())
        || texts.iter().map(|text| text.chars().count()).sum::<usize>() > MAX_BATCH_CHARS
    {
        return Err("字幕翻译批次超出限制".into());
    }

    static CACHE: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();
    let key = |text: &str| format!("{target}:{text}");
    let cache = CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut found = HashMap::new();
    let mut pending = Vec::new();
    {
        let cache = cache.lock().map_err(|_| "字幕翻译缓存不可用")?;
        for text in texts {
            if let Some(translation) = cache.get(&key(text)) {
                found.insert(text.clone(), translation.clone());
            } else if !pending.contains(text) {
                pending.push(text.clone());
            }
        }
    }
    if !pending.is_empty() {
        let client = build_client(proxy, Duration::from_secs(6))?;
        let translated = translate_batch(&client, GOOGLE_TRANSLATE_URL, &pending, target).await;
        let translated = match translated {
            Err(_) if proxy.is_some() => {
                let direct = build_client(None, Duration::from_secs(6))?;
                translate_batch(&direct, GOOGLE_TRANSLATE_URL, &pending, target).await?
            }
            result => result?,
        };
        found.extend(pending.into_iter().zip(translated));
        let mut cache = cache.lock().map_err(|_| "字幕翻译缓存不可用")?;
        if cache.len() >= 8_000 {
            cache.clear();
        }
        cache.extend(
            found
                .iter()
                .map(|(text, translation)| (key(text), translation.clone())),
        );
    }
    Ok(texts.iter().map(|text| found[text].clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_srt_with_comma_millis_and_markup() {
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:03,500\r\n<i>Hello</i> &amp; welcome\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,000\r\n{\\an8}Second line\r\nwraps here\r\n";
        let cues = parse_subtitle_text(srt);
        assert_eq!(cues.len(), 2);
        assert_eq!(
            cues[0],
            SubtitleCue {
                start: 1.0,
                end: 3.5,
                text: "Hello & welcome".into()
            }
        );
        assert_eq!(cues[1].text, "Second line\nwraps here");
        assert!((cues[1].start - 4.0).abs() < 1e-9);
    }

    #[test]
    fn parses_vtt_short_timestamps_and_settings() {
        let vtt = "WEBVTT\nKind: captions\nLanguage: en\n\n00:01.000 --> 00:02.000 align:start position:0%\nshort form\n\nNOTE comment\n\n01:00:00.250 --> 01:00:01.000\nhour form\n";
        let cues = parse_subtitle_text(vtt);
        assert_eq!(cues.len(), 2);
        assert!((cues[0].start - 1.0).abs() < 1e-9);
        assert!((cues[1].start - 3600.25).abs() < 1e-9);
    }

    #[test]
    fn dedups_youtube_rolling_auto_captions() {
        let vtt = "WEBVTT\n\n\
00:00:00.000 --> 00:00:02.000 align:start position:0%\n\
so<00:00:00.500><c> today</c><00:00:01.000><c> we</c>\n\n\
00:00:02.000 --> 00:00:02.010 align:start position:0%\n\
so today we\n \n\n\
00:00:02.010 --> 00:00:04.000 align:start position:0%\n\
so today we\n\
talk<00:00:02.500><c> about</c><00:00:03.000><c> search</c>\n\n\
00:00:04.000 --> 00:00:04.010 align:start position:0%\n\
talk about search\n \n";
        let cues = parse_subtitle_text(vtt);
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["so today we", "talk about search"]);
    }

    #[test]
    fn pc031_recognizes_language_suffixes_without_matching_another_episode() {
        let names = [
            "Lecture [English].srt",
            "Lecture 中英双语字幕.srt",
            "Lecture-简体中文.ass",
            "Lecture.zh-Hans.en.vtt",
            "Lecture 2.srt",
            "Lecture-extra.srt",
            "Lecture.2025.srt",
        ];
        let found = find_sidecar_subtitle_names("Lecture.mp4", &names.map(String::from));
        assert_eq!(found.len(), 4);
        for name in &names[..4] {
            assert!(found.iter().any(|(file, _)| file == name));
        }
    }

    #[test]
    fn pc031_preserves_ass_bilingual_lines_and_commas() {
        let cues = parse_subtitle_text(
            "[Events]\nDialogue: 0,0:00:01.20,0:00:04.50,Default,,0,0,0,,{\\an8}你好\\NHello, world!",
        );
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "你好\nHello, world!");
        assert_eq!((cues[0].start, cues[0].end), (1.2, 4.5));
    }

    #[test]
    fn finds_sidecar_subtitles_for_video() {
        let names: Vec<String> = [
            "Lecture 1.mp4",
            "Lecture 1.en.vtt",
            "Lecture 1.srt",
            "Lecture 1.zh-Hans.vtt",
            "Lecture 10.en.vtt",
            "Lecture 1.mp4.part",
            "notes.txt",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let found = find_sidecar_subtitle_names("Lecture 1.mp4", &names);
        let got: Vec<(&str, &str)> = found
            .iter()
            .map(|(n, l)| (n.as_str(), l.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Lecture 1.en.vtt", "en"),
                ("Lecture 1.srt", ""),
                ("Lecture 1.zh-Hans.vtt", "zh-hans")
            ]
        );
    }

    #[test]
    fn parses_translation_provider_responses() {
        let g_multi = json!([["你好", "en"], ["世界", "en"]]);
        assert_eq!(
            parse_google_response(&g_multi, 2).unwrap(),
            vec!["你好", "世界"]
        );
        let g_single = json!(["你好", "en"]);
        assert_eq!(parse_google_response(&g_single, 1).unwrap(), vec!["你好"]);
        assert!(parse_google_response(&json!([["", "en"]]), 1).is_err());
        assert!(parse_google_response(&g_multi, 3).is_err());
    }

    type Exchange = (&'static str, Option<&'static str>, String);
    async fn read_subtitles_from_openlist(exchanges: Vec<Exchange>) -> Vec<SubtitleCue> {
        let mut result = read_tracks_from_openlist(exchanges).await;
        assert_eq!(result.len(), 1);
        result.remove(0)
    }

    async fn read_tracks_from_openlist(exchanges: Vec<Exchange>) -> Vec<Vec<SubtitleCue>> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (method_and_target, cloud_path, body) in exchanges {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), format!("{method_and_target} HTTP/1.1"));
                let mut length = 0;
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut request = vec![0; length];
                socket.read_exact(&mut request).await.unwrap();
                if let Some(path) = cloud_path {
                    let data: Value = serde_json::from_slice(&request).unwrap();
                    assert_eq!(data["path"], path);
                    if method_and_target.ends_with("/list") {
                        assert_eq!(data["refresh"], true);
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });
        let client = build_client(None, Duration::from_secs(3)).unwrap();
        let result = load_video_subtitles(
            &client,
            &format!("http://{addr}"),
            "test",
            "/quark/Study/Lecture.mp4",
            None,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        result
    }

    #[tokio::test]
    async fn pc031_reads_both_originals_across_directories() {
        let metadata = json!({"code":200,"data":{"size":80}}).to_string();
        let tracks = read_tracks_from_openlist(vec![
            (
                "POST /api/fs/list",
                Some("/quark/Study/字幕"),
                json!({"code":200,"data":{"content":[{"name":"Lecture.en.vtt","is_dir":false}]}})
                    .to_string(),
            ),
            (
                "POST /api/fs/get",
                Some("/quark/Study/字幕/Lecture.en.vtt"),
                metadata.clone(),
            ),
            (
                "GET /d/quark/Study/%E5%AD%97%E5%B9%95/Lecture.en.vtt",
                None,
                "WEBVTT\n\n00:01.000 --> 00:04.000\nHello!\n".into(),
            ),
            (
                "POST /api/fs/list",
                Some("/quark/Study"),
                json!({"code":200,"data":{"content":[{"name":"Lecture.zh.srt","is_dir":false}]}})
                    .to_string(),
            ),
            (
                "POST /api/fs/get",
                Some("/quark/Study/Lecture.zh.srt"),
                metadata,
            ),
            (
                "GET /d/quark/Study/Lecture.zh.srt",
                None,
                "1\n00:00:01,300 --> 00:00:04,500\n你好！\n".into(),
            ),
        ])
        .await;
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0][0].text, "Hello!");
        assert_eq!(tracks[1][0].text, "你好！");
        assert_eq!(tracks[1][0].start, 1.3);
    }

    #[tokio::test]
    async fn reads_the_dedicated_subtitle_folder_first() {
        assert_eq!(subtitle_directory("/quark/Study"), "/quark/Study/字幕");
        let cues = read_subtitles_from_openlist(vec![
            (
                "POST /api/fs/list",
                Some("/quark/Study/字幕"),
                json!({
                    "code":200, "data":{"content":[{"name":"Lecture.en.vtt","is_dir":false}]}
                })
                .to_string(),
            ),
            (
                "POST /api/fs/get",
                Some("/quark/Study/字幕/Lecture.en.vtt"),
                json!({
                    "code":200, "data":{"size":80}
                })
                .to_string(),
            ),
            (
                "GET /d/quark/Study/%E5%AD%97%E5%B9%95/Lecture.en.vtt",
                None,
                "WEBVTT\n\n00:02.000 --> 00:04.000\nCurrent caption\n".to_string(),
            ),
            (
                "POST /api/fs/list",
                Some("/quark/Study"),
                json!({"code":200,"data":{"content":[]}}).to_string(),
            ),
        ])
        .await;
        assert_eq!(
            cues,
            [SubtitleCue {
                start: 2.0,
                end: 4.0,
                text: "Current caption".into()
            }]
        );
    }

    #[tokio::test]
    async fn falls_back_to_sidecar_when_the_subtitle_folder_is_missing() {
        let cues = read_subtitles_from_openlist(vec![
            (
                "POST /api/fs/list",
                Some("/quark/Study/字幕"),
                json!({
                    "code":404, "message":"object not found"
                })
                .to_string(),
            ),
            (
                "POST /api/fs/list",
                Some("/quark/Study"),
                json!({
                    "code":200, "data":{"content":[
                        {"name":"Lecture.en.vtt","is_dir":true},
                        {"name":"Lecture.en.srt","is_dir":false}
                    ]}
                })
                .to_string(),
            ),
            (
                "POST /api/fs/get",
                Some("/quark/Study/Lecture.en.srt"),
                json!({
                    "code":200, "data":{"size":80}
                })
                .to_string(),
            ),
            (
                "GET /d/quark/Study/Lecture.en.srt",
                None,
                "1\n00:00:01,000 --> 00:00:03,000\nExisting caption\n".to_string(),
            ),
        ])
        .await;
        assert_eq!(
            cues,
            [SubtitleCue {
                start: 1.0,
                end: 3.0,
                text: "Existing caption".into()
            }]
        );
    }

    #[tokio::test]
    async fn requests_batch_translation_and_preserves_response_order() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert_eq!(
                line.trim_end(),
                "POST /translate?client=gtx&sl=auto&tl=zh-CN HTTP/1.1"
            );

            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut request_body = vec![0; length];
            socket.read_exact(&mut request_body).await.unwrap();
            assert_eq!(request_body, b"q=First+line.&q=Second+line.");
            let response = r#"[["第一行。","en"],["第二行。","en"]]"#;
            socket.get_mut().write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                ).as_bytes()
            ).await.unwrap();
        });
        let client = build_client(None, Duration::from_secs(5)).unwrap();
        let result = translate_batch(
            &client,
            &format!("http://{address}/translate"),
            &["First line.".into(), "Second line.".into()],
            "zh-CN",
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(result, ["第一行。", "第二行。"]);
    }

    #[test]
    fn preserves_repeated_dialogue_and_gaps_in_srt() {
        let cues = parse_subtitle_text(
            "1\n00:01.000 --> 00:02.000\nYes.\n\n2\n00:04.000 --> 00:05.000\nYes.",
        );
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].end, 2.0);
        assert_eq!(cues[1].start, 4.0);
    }

    #[tokio::test]
    async fn pc031_ingest_keeps_both_available_originals() {
        let info = json!({"subtitles":{
            "en":[{"ext":"vtt","data":"WEBVTT\n\n00:01.000 --> 00:02.000\nHello"}],
            "zh-Hans":[{"ext":"srt","data":"1\n00:01,000 --> 00:02,000\n你好"}]
        }});
        let url = "https://example.com/lecture";
        let tracks = crate::video_captions::ytdlp_caption_tracks(&info, url);
        let file =
            crate::video_captions::download_caption_tracks(&reqwest::Client::new(), url, tracks)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(file.language, "en");
        let other = file.companion.unwrap();
        assert_eq!(other.language, "zh-Hans");
        assert!(std::str::from_utf8(&other.data).unwrap().contains("你好"));
    }

    #[test]
    fn prefers_original_english_captions_and_checks_the_url() {
        let player = json!({"captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [
            {"languageCode": "en", "kind": "asr", "baseUrl": "https://www.youtube.com/api/timedtext?v=auto"},
            {"languageCode": "en", "baseUrl": "https://example.com/api/timedtext?v=wrong"},
            {"languageCode": "en-GB", "baseUrl": "https://www.youtube.com/api/timedtext?v=manual&fmt=srv3"}
        ]}}});
        let tracks = crate::video_captions::youtube_caption_tracks(&player);
        let selected = tracks[0].url.as_ref().unwrap();
        assert_eq!(selected.query(), Some("v=manual&fmt=vtt"));
    }
}
