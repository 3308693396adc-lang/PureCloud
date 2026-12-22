use crate::config::ConflictPolicy;
use crate::proxy::ResolvedProxy;
use crate::subtitle_translate::{parse_subtitle_text, subtitle_directory, SUBTITLE_MAX_BYTES};
use crate::transfer::{TransferEngine, TransferTaskState, VideoIngestStage};
use bytes::Bytes;
use regex::Regex;
use reqwest::{Client, Url};
use serde_json::Value;
use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone)]
pub(crate) struct CaptionTrack {
    language: String,
    pub(crate) url: Option<Url>,
    inline: Option<String>,
}

impl CaptionTrack {
    pub(crate) fn remote(base: &Url, language: &str, raw_url: &str) -> Option<Self> {
        let url = base.join(raw_url).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        Some(Self {
            language: language.to_owned(),
            url: Some(url),
            inline: None,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) enum CaptionSource {
    Tracks(Vec<CaptionTrack>),
    Bilibili { bvid: String, cid: u64 },
    Twitter { direct: Vec<CaptionTrack>, masters: Vec<Url> },
}

#[path = "twitter_captions.rs"]
mod twitter;
pub(crate) use twitter::twitter_cdn;

#[cfg(windows)]
pub(crate) async fn download_twitter_info(
    client: &Client, page: &str, info: &Value,
) -> Result<Option<CaptionFile>, String> {
    let mut direct = ytdlp_caption_tracks(info, page);
    direct.retain(|t| t.url.as_ref().is_some_and(twitter_cdn));
    for key in ["subtitles", "automatic_captions"] {
        for (lang, entries) in info[key].as_object().into_iter().flatten() {
            for entry in entries.as_array().into_iter().flatten() {
                if let Some(url) = entry["url"].as_str().and_then(|s| Url::parse(s).ok()).filter(twitter_cdn) {
                    if !direct.iter().any(|t|t.url.as_ref()==Some(&url)) {
                        direct.push(CaptionTrack {language:lang.clone(),url:Some(url),inline:None});
                    }
                }
            }
        }
    }
    let mut masters = Vec::new();
    for value in info["formats"].as_array().into_iter().flatten().chain(std::iter::once(info)) {
        if let Some(url) = value["manifest_url"].as_str().and_then(|s|Url::parse(s).ok()).filter(twitter_cdn) {
            if !masters.contains(&url) && masters.len()<3 { masters.push(url); }
        }
    }
    twitter::download(client, direct, masters).await
}

pub(crate) fn youtube_caption_tracks(player: &Value) -> Vec<CaptionTrack> {
    let mut tracks = player
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|track| {
            let lang = track["languageCode"].as_str()?;
            let base = Url::parse(track["baseUrl"].as_str()?).ok()?;
            if base.scheme() != "https"
                || !matches!(
                    base.host_str(),
                    Some("www.youtube.com" | "youtube.com" | "m.youtube.com")
                )
                || base.path() != "/api/timedtext"
            {
                return None;
            }
            let priority = (
                lang != "en" && !lang.starts_with("en-"),
                track["kind"] == "asr",
                lang != "en",
            );
            Some((priority, lang, base))
        })
        .collect::<Vec<_>>();
    tracks.sort_by_key(|(priority, _, _)| *priority);
    tracks
        .into_iter()
        .flat_map(|(_, lang, url)| {
            let query: Vec<_> = url
                .query_pairs()
                .into_owned()
                .filter(|(key, _)| key != "fmt")
                .collect();
            ["vtt", "json3"].into_iter().filter_map(move |format| {
                let mut url = url.clone();
                url.query_pairs_mut()
                    .clear()
                    .extend_pairs(&query)
                    .append_pair("fmt", format);
                CaptionTrack::remote(&url, lang, url.as_str())
            })
        })
        .collect()
}

/// 优先试 InnerTube 的首选轨道，再让两种来源都能进入有限的尝试队列。
pub(crate) fn merge_youtube_caption_tracks(
    innertube_tracks: Vec<CaptionTrack>,
    watch_fallback_tracks: Vec<CaptionTrack>,
) -> Vec<CaptionTrack> {
    let mut seen = std::collections::HashSet::new();
    let mut preferred = innertube_tracks.into_iter();
    let mut fallback = watch_fallback_tracks.into_iter();
    let mut ordered: Vec<_> = preferred.by_ref().take(2).collect();
    for item in preferred {
        ordered.extend(fallback.next());
        ordered.push(item);
    }
    ordered
        .into_iter()
        .chain(fallback)
        .filter(|track| {
            track
                .url
                .as_ref()
                .is_none_or(|url| seen.insert(url.clone()))
        })
        .collect()
}

pub(crate) fn pornhub_caption_tracks(flashvars: &Value, page_url: &str) -> Vec<CaptionTrack> {
    Url::parse(page_url)
        .ok()
        .and_then(|page| {
            CaptionTrack::remote(&page, "en", flashvars["closedCaptionsFile"].as_str()?)
        })
        .into_iter()
        .collect()
}

pub(crate) fn douyin_caption_tracks(item: &Value, page_url: &str) -> Vec<CaptionTrack> {
    let Ok(page) = Url::parse(page_url) else {
        return Vec::new();
    };
    let direct_tracks = ["/video/subtitleInfos", "/video/cla_info/caption_infos"]
        .into_iter()
        .filter_map(|path| item.pointer(path)?.as_array())
        .flatten()
        .filter_map(|track| {
            let url = track["Url"].as_str().or_else(|| track["url"].as_str())?;
            let lang = track["LanguageCodeName"]
                .as_str()
                .or_else(|| track["lang"].as_str());
            CaptionTrack::remote(&page, lang.unwrap_or("und"), url)
        });
    let automatic_tracks = item["interaction_stickers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sticker| {
            sticker
                .pointer("/auto_video_caption_info/auto_captions")?
                .as_array()
        })
        .flatten()
        .filter_map(|track| {
            let url = track.pointer("/url/url_list/0")?.as_str()?;
            CaptionTrack::remote(&page, track["language"].as_str().unwrap_or("und"), url)
        });
    direct_tracks.chain(automatic_tracks).collect()
}

pub(crate) fn xiaohongshu_caption_tracks(note: &Value, page_url: &str) -> Vec<CaptionTrack> {
    let Ok(page) = Url::parse(page_url) else {
        return Vec::new();
    };
    let media = &note["video"]["mediaV2"];
    let decoded = media
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    [
        decoded
            .as_ref()
            .unwrap_or(media)
            .pointer("/video/subtitles"),
        note.pointer("/video/media/video/subtitles"),
        note.pointer("/video/subtitles"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_object)
    .flat_map(|languages| {
        let mut ordered = languages.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|(lang, _)| match lang.as_str() {
            "source" => 0,
            "zh-CN" => 1,
            _ => 2,
        });
        ordered
    })
    .filter_map(|(key, tracks)| Some((key, tracks.as_array()?)))
    .flat_map(|(key, tracks)| tracks.iter().map(move |track| (key, track)))
    .filter_map(|(key, track)| {
        let lang = if key == "source" {
            track["language"].as_str().unwrap_or("und")
        } else {
            key
        };
        CaptionTrack::remote(&page, lang, track["url"].as_str()?)
    })
    .collect()
}

pub(crate) fn webpage_caption_tracks(html: &str, page_url: &str) -> Vec<CaptionTrack> {
    static TRACK_TAG: OnceLock<Regex> = OnceLock::new();
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    let Ok(page) = Url::parse(page_url) else {
        return Vec::new();
    };
    let tags = TRACK_TAG.get_or_init(|| Regex::new(r"(?is)<track\s+([^>]+)>").unwrap());
    let attributes = ATTRIBUTE.get_or_init(|| {
        Regex::new(r#"(?i)\b(kind|src|srclang)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).unwrap()
    });
    tags.captures_iter(html)
        .filter_map(|tag| {
            let mut kind = "subtitles";
            let mut lang = "und";
            let mut src = "";
            for attr in attributes.captures_iter(tag.get(1)?.as_str()) {
                let value = attr
                    .get(2)
                    .or_else(|| attr.get(3))
                    .or_else(|| attr.get(4))?
                    .as_str();
                match attr[1].to_ascii_lowercase().as_str() {
                    "kind" => kind = value,
                    "src" => src = value,
                    "srclang" => lang = value,
                    _ => {}
                }
            }
            if src.is_empty()
                || !(kind.eq_ignore_ascii_case("subtitles")
                    || kind.eq_ignore_ascii_case("captions"))
            {
                return None;
            }
            CaptionTrack::remote(&page, lang, &src.replace("&amp;", "&"))
        })
        .collect()
}

pub(crate) async fn bilibili_caption_tracks(
    client: &Client,
    endpoint: Url,
    bvid: &str,
    cid: u64,
) -> Result<Vec<CaptionTrack>, String> {
    let query = [("bvid", bvid), ("cid", &cid.to_string())];
    let response = client
        .get(endpoint.clone())
        .header(reqwest::header::REFERER, "https://www.bilibili.com/")
        .query(&query)
        .send()
        .await
        .map_err(|_| "无法连接 B 站字幕服务")?;
    if !response.status().is_success() {
        return Err(format!(
            "B 站字幕服务返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    let info: Value = response.json().await.map_err(|_| "无法读取 B 站字幕列表")?;
    if info["code"] != 0 {
        return Err("B 站未返回字幕列表".into());
    }
    let mut tracks = info
        .pointer("/data/subtitle/subtitles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|track| {
            let lang = track["lan"].as_str()?;
            let source = CaptionTrack::remote(&endpoint, lang, track["subtitle_url"].as_str()?)?;
            Some((
                lang.starts_with("ai-"),
                !lang.trim_start_matches("ai-").starts_with("zh"),
                source,
            ))
        })
        .collect::<Vec<_>>();
    tracks.sort_by_key(|(automatic, non_chinese, _)| (*automatic, *non_chinese));
    if tracks.is_empty()
        && info
            .pointer("/data/need_login_subtitle")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return Err("B 站字幕需要登录后读取".into());
    }
    Ok(tracks.into_iter().map(|(_, _, track)| track).collect())
}

#[cfg(windows)]
pub(crate) fn ytdlp_caption_tracks(info: &Value, page_url: &str) -> Vec<CaptionTrack> {
    let Ok(page) = Url::parse(page_url) else {
        return Vec::new();
    };
    let is_youtube = matches!(
        page.host_str(),
        Some("youtube.com" | "www.youtube.com" | "youtu.be" | "m.youtube.com")
    );
    let primary_lang = info["language"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut tracks = ["subtitles", "automatic_captions"]
        .into_iter()
        .enumerate()
        .filter_map(|(auto, key)| Some((auto, info[key].as_object()?)))
        .flat_map(|(auto, languages)| {
            languages
                .iter()
                .map(move |(lang, items)| (auto, lang, items))
        })
        .filter(|(_, lang, _)| lang.as_str() != "danmaku" && lang.as_str() != "live_chat")
        .filter_map(|(auto, lang, items)| Some((auto, lang, items.as_array()?)))
        .flat_map(|(auto, lang, items)| items.iter().map(move |item| (auto, lang, item)))
        .filter_map(|(auto, lang, item)| {
            let format_rank = match item["ext"].as_str()? {
                "vtt" => 0,
                "srt" => 1,
                "json3" | "json" => 2,
                _ => return None,
            };
            let track = if let Some(data) = item["data"]
                .as_str()
                .filter(|data| data.len() <= SUBTITLE_MAX_BYTES)
            {
                CaptionTrack {
                    language: lang.clone(),
                    url: None,
                    inline: Some(data.to_owned()),
                }
            } else {
                CaptionTrack::remote(&page, lang, item["url"].as_str()?)?
            };
            if is_youtube
                && track
                    .url
                    .as_ref()
                    .is_some_and(|url| url.query_pairs().any(|(key, _)| key == "tlang"))
            {
                return None;
            }
            let lower_lang = lang.to_ascii_lowercase();
            let base_lang = lower_lang.trim_end_matches("-orig");
            let is_orig = lower_lang.ends_with("-orig") || lower_lang == "source";
            let matches_video_lang = primary_lang.as_deref().is_some_and(|pl| {
                let pl_prefix = pl.split('-').next().unwrap_or(pl);
                base_lang == pl
                    || base_lang.starts_with(&format!("{pl}-"))
                    || base_lang == pl_prefix
                    || base_lang.starts_with(&format!("{pl_prefix}-"))
            });
            let is_english = base_lang == "en" || base_lang.starts_with("en-");
            let is_chinese = base_lang == "zh" || base_lang.starts_with("zh-");
            let language_rank = if matches_video_lang && is_orig {
                0
            } else if matches_video_lang {
                1
            } else if is_english && is_orig {
                2
            } else if is_english {
                3
            } else if is_chinese && is_orig {
                4
            } else if is_chinese {
                5
            } else if is_orig {
                6
            } else {
                7
            };
            let priority = if is_youtube {
                (
                    usize::from(language_rank >= 6),
                    auto,
                    language_rank,
                    format_rank,
                )
            } else {
                (
                    auto,
                    usize::from(lang.starts_with("ai-")),
                    language_rank,
                    format_rank,
                )
            };
            Some((priority, track))
        })
        .collect::<Vec<_>>();
    tracks.sort_by_key(|(priority, _)| *priority);
    tracks.into_iter().map(|(_, track)| track).collect()
}

#[derive(Debug)]
pub(crate) struct CaptionFile {
    pub(crate) language: String,
    pub(crate) extension: &'static str,
    pub(crate) data: Bytes,
    pub(crate) companion: Option<Box<CaptionFile>>,
}

fn cue_timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn json_caption_to_vtt(text: &str) -> Option<String> {
    let json: Value = serde_json::from_str(text).ok()?;
    let mut vtt = String::from("WEBVTT\n\n");
    fn append(vtt: &mut String, start: f64, end: f64, text: &str) {
        use std::fmt::Write;
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end.round() <= start.round() {
            return;
        }
        let text = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        if !text.is_empty() {
            let _ = writeln!(
                vtt,
                "{} --> {}\n{text}\n",
                cue_timestamp(start.round() as u64),
                cue_timestamp(end.round() as u64)
            );
        }
    }
    if let Some(entries) = json["body"].as_array() {
        for cue in entries {
            if let (Some(start), Some(end), Some(text)) = (
                cue["from"].as_f64(),
                cue["to"].as_f64(),
                cue["content"].as_str(),
            ) {
                append(&mut vtt, start * 1000.0, end * 1000.0, text);
            }
        }
    } else if let Some(entries) = json["utterances"].as_array() {
        for cue in entries {
            if let (Some(start), Some(end), Some(text)) = (
                cue["start_time"].as_f64(),
                cue["end_time"].as_f64(),
                cue["text"].as_str(),
            ) {
                append(&mut vtt, start, end, text);
            }
        }
    } else if let Some(entries) = json["events"].as_array() {
        for cue in entries {
            if let (Some(start), Some(duration), Some(parts)) = (
                cue["tStartMs"].as_f64(),
                cue["dDurationMs"].as_f64(),
                cue["segs"].as_array(),
            ) {
                let text = parts
                    .iter()
                    .filter_map(|part| part["utf8"].as_str())
                    .collect::<String>();
                append(&mut vtt, start, start + duration, &text);
            }
        }
    }
    Some(vtt)
}

fn prepare_caption(language: &str, input: Bytes) -> Result<CaptionFile, String> {
    let text = std::str::from_utf8(&input).map_err(|_| "字幕不是 UTF-8 文本")?;
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let (data, extension) = if text.starts_with(['{', '[']) {
        let vtt = json_caption_to_vtt(text).ok_or("来源返回了无法读取的字幕数据")?;
        (Bytes::from(vtt), "vtt")
    } else if text.starts_with("WEBVTT") {
        (input, "vtt")
    } else if text
        .lines()
        .next()
        .is_some_and(|line| line.trim().parse::<usize>().is_ok() || line.contains("-->"))
    {
        (input, "srt")
    } else {
        return Err("来源未返回可读字幕".into());
    };
    if data.len() > SUBTITLE_MAX_BYTES
        || parse_subtitle_text(std::str::from_utf8(&data).unwrap_or_default()).is_empty()
    {
        return Err("字幕为空、无有效时间轴或超过大小上限".into());
    }
    let language = language.trim_start_matches("ai-").trim_end_matches("-orig");
    let language = if language.is_empty()
        || language.len() > 16
        || !language
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_')
    {
        "und"
    } else {
        language
    };
    Ok(CaptionFile {
        language: language.to_owned(),
        extension,
        data,
        companion: None,
    })
}

async fn download_caption_bytes(
    client: &Client,
    url: &Url,
    referer: &str,
) -> Result<Bytes, String> {
    let mut request = client.get(url.clone()).timeout(Duration::from_secs(4));
    if let Ok(mut page) = Url::parse(referer) {
        // CDN 不需要分享令牌或页面签名。
        page.set_query(None);
        page.set_fragment(None);
        request = request.header(reqwest::header::REFERER, page.as_str());
    }
    let mut response = request.send().await.map_err(|_| "无法连接字幕来源")?;
    if !response.status().is_success() {
        return Err(format!("字幕来源返回 HTTP {}", response.status().as_u16()));
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "字幕下载中断")? {
        if data.len() + chunk.len() > SUBTITLE_MAX_BYTES {
            return Err("字幕文件超过大小上限".into());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data.into())
}

pub(crate) async fn download_caption_tracks(
    client: &Client,
    referer: &str,
    tracks: Vec<CaptionTrack>,
) -> Result<Option<CaptionFile>, String> {
    download_caption_tracks_with_fallback(client, None, referer, tracks).await
}

pub(crate) async fn download_caption_tracks_with_fallback(
    client: &Client,
    anonymous: Option<&Client>,
    referer: &str,
    tracks: Vec<CaptionTrack>,
) -> Result<Option<CaptionFile>, String> {
    // Fetch the other original if offered. It must not delay or invalidate
    // the first usable file when a provider returns a dead alternate URL.
    let family = |tag: &str| match tag.trim_start_matches("ai-").split(['-', '_']).next() {
        Some("en" | "eng") => Some("en"),
        Some("zh" | "chs" | "cht" | "chi" | "cmn") => Some("zh"),
        _ => None,
    };
    let mut tracks = tracks;
    let mut alternate = Vec::new();
    if let Some(first) = tracks.first().and_then(|track| family(&track.language)) {
        let other = if first == "en" { "zh" } else { "en" };
        (alternate, tracks) = tracks
            .into_iter()
            .partition(|track| family(&track.language) == Some(other));
    }
    let started = tokio::time::Instant::now();
    let main = first_caption(client, anonymous, referer, tracks).await;
    if alternate.is_empty() {
        return main;
    }
    match main {
        Ok(Some(mut file)) => {
            let budget = Duration::from_secs(42)
                .saturating_sub(started.elapsed())
                .min(Duration::from_secs(4));
            if let Ok(Ok(Some(second))) =
                tokio::time::timeout(budget, first_caption(client, anonymous, referer, alternate))
                    .await
            {
                file.companion = Some(Box::new(second));
            }
            Ok(Some(file))
        }
        _ => first_caption(client, anonymous, referer, alternate).await,
    }
}

async fn first_caption(
    client: &Client,
    anonymous: Option<&Client>,
    referer: &str,
    tracks: Vec<CaptionTrack>,
) -> Result<Option<CaptionFile>, String> {
    use futures_util::{stream, StreamExt};
    let mut last_error = None;
    let mut urls = std::collections::HashSet::new();
    let candidates = tracks
        .into_iter()
        .filter(|track| {
            track
                .url
                .as_ref()
                .is_none_or(|url| urls.insert(url.clone()))
        })
        .take(16);
    let mut pending = stream::iter(candidates)
        .map(|track| async move {
            if let Some(data) = track.inline {
                return prepare_caption(&track.language, Bytes::from(data)).map(Some);
            }
            let Some(url) = track.url else { return Ok(None) };
            let primary = download_caption_bytes(client, &url, referer)
                .await
                .and_then(|bytes| prepare_caption(&track.language, bytes));
            match (primary, anonymous) {
                (Ok(file), _) => Ok(Some(file)),
                (Err(error), None) => Err(error),
                (Err(_), Some(fallback)) => download_caption_bytes(fallback, &url, referer)
                    .await
                    .and_then(|bytes| prepare_caption(&track.language, bytes))
                    .map(Some),
            }
        })
        .buffered(4);
    while let Some(result) = pending.next().await {
        match result {
            Ok(Some(file)) => return Ok(Some(file)),
            Ok(None) => {}
            Err(error) => last_error = Some(error),
        }
    }
    last_error.map_or(Ok(None), Err)
}

pub(crate) async fn download_native_caption(
    source: CaptionSource,
    page_url: &str,
    paths: &crate::paths::AppPaths,
    proxy: &ResolvedProxy,
) -> Result<Option<CaptionFile>, String> {
    let youtube_watch = crate::mobile_video_engine::extract_youtube_video_id(page_url)
        .map(|id| format!("https://www.youtube.com/watch?v={id}"));
    let referer = if matches!(&source, CaptionSource::Bilibili { .. }) {
        "https://www.bilibili.com/"
    } else {
        youtube_watch.as_deref().unwrap_or(page_url)
    };
    let client = crate::mobile_video_engine::build_caption_http_client(referer, paths, proxy)?;
    let tracks = match source {
        CaptionSource::Twitter { direct, masters } => {
            let anonymous = crate::mobile_video_engine::build_anonymous_caption_http_client(referer, paths, proxy)?;
            return twitter::download(&anonymous, direct, masters).await;
        }
        CaptionSource::Tracks(tracks) => tracks,
        CaptionSource::Bilibili { bvid, cid } => {
            let endpoint = Url::parse("https://api.bilibili.com/x/player/wbi/v2")
                .expect("Bilibili subtitle endpoint");
            bilibili_caption_tracks(&client, endpoint, &bvid, cid).await?
        }
    };
    let anonymous = youtube_watch.as_ref().and_then(|_| {
        crate::mobile_video_engine::build_anonymous_caption_http_client(referer, paths, proxy).ok()
    });
    download_caption_tracks_with_fallback(&client, anonymous.as_ref(), referer, tracks).await
}

pub(crate) async fn download_webpage_caption(
    page: &str,
    paths: &crate::paths::AppPaths,
    proxy: &ResolvedProxy,
) -> Result<Option<CaptionFile>, String> {
    let client = crate::mobile_video_engine::build_caption_http_client(page, paths, proxy)?;
    let response = client
        .get(page)
        .send()
        .await
        .map_err(|_| "无法连接字幕来源")?;
    if !response.status().is_success() {
        return Err(format!("字幕来源返回 HTTP {}", response.status().as_u16()));
    }
    let url = response.url().to_string();
    let html = response.text().await.map_err(|_| "无法读取字幕来源页面")?;
    download_caption_tracks(&client, &url, webpage_caption_tracks(&html, &url)).await
}

pub(crate) async fn complete_video_ingest(
    engine: &TransferEngine,
    task_id: &str,
    video: Option<(String, u64)>,
    policy: ConflictPolicy,
    captions: Option<impl Future<Output = Result<Option<CaptionFile>, String>>>,
) -> Result<TransferTaskState, String> {
    let Some((path, size)) = video else {
        return Ok(TransferTaskState::Skipped);
    };
    engine
        .mark_video_ingest_verified(task_id, &path, size)
        .await;
    let mut files = 1;
    if let Some(captions) = captions {
        engine
            .set_video_ingest_stage(task_id, VideoIngestStage::DownloadingSubtitles)
            .await;
        let result = match tokio::time::timeout(Duration::from_secs(45), captions).await {
            Ok(Ok(Some(file))) => {
                engine
                    .set_video_ingest_stage(task_id, VideoIngestStage::SavingSubtitles)
                    .await;
                let (dir, video_name) = path.rsplit_once('/').ok_or("视频路径缺少目录")?;
                let stem = video_name
                    .rsplit_once('.')
                    .map_or(video_name, |(stem, _)| stem);
                let companion = file.companion;
                let name = format!("{stem}.{}.{}", file.language, file.extension);
                let policy = if policy == ConflictPolicy::Overwrite {
                    policy
                } else {
                    ConflictPolicy::Skip
                };
                let primary = engine
                    .upload_video_subtitle_verified(
                        &subtitle_directory(dir),
                        &name,
                        file.data,
                        policy,
                    )
                    .await;
                if let Some(other) = companion {
                    let name = format!("{stem}.{}.{}", other.language, other.extension);
                    let secondary = engine
                        .upload_video_subtitle_verified(
                            &subtitle_directory(dir),
                            &name,
                            other.data,
                            policy,
                        )
                        .await;
                    if primary.is_ok() && secondary.is_ok() {
                        files += 1;
                    }
                    primary.or(secondary).map(|_| true)
                } else {
                    primary.map(|_| true)
                }
            }
            Ok(Ok(None)) => Ok(false),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("读取字幕来源超时".into()),
        };
        let notice = match result {
            Ok(true) => {
                files += 1;
                None
            }
            Ok(false) => Some("来源未提供可下载字幕".to_owned()),
            Err(error) => Some(format!("字幕未保存：{error}")),
        };
        if let Some(notice) = notice {
            engine.set_video_subtitle_notice(task_id, notice).await;
        }
    }
    engine
        .update_external_progress(
            task_id,
            Some(size),
            Some(size),
            Some(0),
            Some(TransferTaskState::Completed),
            Some(files),
            Some(files),
            Some(path),
            Some(true),
            true,
        )
        .await;
    Ok(TransferTaskState::Completed)
}
