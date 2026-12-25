//! Fold both public responses for the selected attachment. Resolution is the
//! actual shorter edge, never inferred from bitrate or rounded up to a preset.
use super::{
    CachedNativeMedia, NativeMediaItemMeta, NativeStreamSource, NativeStreamVariant,
    DESKTOP_CHROME_UA,
};
use crate::video_captions::{twitter_cdn, CaptionSource, CaptionTrack};
use reqwest::{Client, Url};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

async fn metadata(client: &Client, url: String) -> Option<Value> {
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(9))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > 4 * 1024 * 1024 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

pub(super) async fn fetch(
    client: &Client,
    page: &str,
    id: &str,
) -> Result<CachedNativeMedia, String> {
    let (fx, syn) = tokio::join!(
        metadata(client, format!("https://api.fxtwitter.com/status/{id}")),
        metadata(
            client,
            format!(
                "https://cdn.syndication.twimg.com/tweet-result?id={id}&lang=en&token=4c2mmul6mnh"
            )
        )
    );
    resolve(page, id, &fx.unwrap_or_default(), &syn.unwrap_or_default())
}

fn edge(url: &Url, v: &Value) -> Option<u32> {
    url.path_segments()?
        .find_map(|segment| {
            let (a, b) = segment.split_once(['x', 'X'])?;
            Some(a.parse::<u32>().ok()?.min(b.parse::<u32>().ok()?))
        })
        .or_else(|| u32::try_from(v["width"].as_u64()?.min(v["height"].as_u64()?)).ok())
        .filter(|n| (1..=16384).contains(n))
}

fn collect_tracks(value: &Value, lang: &str, tracks: &mut Vec<CaptionTrack>, depth: usize) {
    if depth > 3 || tracks.len() >= 16 {
        return;
    }
    let language = value["language"]
        .as_str()
        .or_else(|| value["lang"].as_str())
        .unwrap_or(lang);
    if let Some(raw) = value
        .as_str()
        .or_else(|| value["url"].as_str())
        .or_else(|| value["src"].as_str())
    {
        if let Some(url) = Url::parse(raw).ok().filter(twitter_cdn) {
            if let Some(t) = CaptionTrack::remote(&url, language, raw) {
                tracks.push(t)
            }
        }
    } else if let Some(arr) = value.as_array() {
        for item in arr.iter().take(32) {
            collect_tracks(item, language, tracks, depth + 1)
        }
    } else if let Some(obj) = value.as_object() {
        for (key, item) in obj.iter().take(32) {
            collect_tracks(item, key, tracks, depth + 1)
        }
    }
}

fn twitter_image_ext(url: &Url) -> String {
    if let Some((_, fmt)) = url.query_pairs().find(|(k, _)| k == "format") {
        let f = fmt.trim().to_ascii_lowercase();
        if matches!(f.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif") {
            return if f == "jpeg" { "jpg".into() } else { f };
        }
    }
    let path = url.path().to_ascii_lowercase();
    for ext in ["png", "webp", "gif", "jpeg", "jpg"] {
        if path.ends_with(&format!(".{ext}")) {
            return if ext == "jpeg" { "jpg".into() } else { ext.into() };
        }
    }
    "jpg".into()
}

fn best_mp4_from_video_node(node: &Value) -> Option<(u32, Url)> {
    let mut best: Option<(u32, u64, Url)> = None;
    let vi = node.get("video_info").unwrap_or(node);
    for v in vi["variants"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(node["variants"].as_array().into_iter().flatten())
        .chain(node["formats"].as_array().into_iter().flatten())
        .chain(std::iter::once(node))
    {
        let Some(url) = v["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .filter(twitter_cdn)
        else {
            continue;
        };
        let mime = v["content_type"]
            .as_str()
            .or_else(|| v["container"].as_str())
            .or_else(|| v["type"].as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let path = url.path().to_ascii_lowercase();
        if matches!(mime.as_str(), "video/mp4" | "mp4") || path.ends_with(".mp4") {
            let br = v["bitrate"]
                .as_u64()
                .or_else(|| v["bit_rate"].as_u64())
                .unwrap_or_default();
            let h = edge(&url, v).or_else(|| edge(&url, node)).unwrap_or(0);
            if best.as_ref().is_none_or(|(bh, bbr, _)| (h, br) > (*bh, *bbr)) {
                best = Some((h, br, url));
            }
        }
    }
    best.map(|(h, _, url)| (h, url))
}

fn collect_mixed_twitter_media(
    fx: &Value,
    syn: &Value,
) -> Option<(Vec<NativeStreamVariant>, HashMap<String, NativeMediaItemMeta>, String)> {
    enum RawTwitterSlide {
        Photo { url: Url, ext: String },
        Video { url: Url, height: u32, thumb: Option<String>, duration: Option<f64> },
    }

    let mut slides: Vec<RawTwitterSlide> = Vec::new();
    let mut seen_urls = std::collections::HashSet::<String>::new();
    let tweet = &fx["tweet"];

    if let Some(all) = tweet.pointer("/media/all").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        for item in all {
            let kind = item["type"].as_str().unwrap_or("").to_ascii_lowercase();
            if kind == "photo" || kind == "image" {
                if let Some(url) = item["url"].as_str().and_then(|s| Url::parse(s).ok()).filter(twitter_cdn) {
                    if seen_urls.insert(url.to_string()) {
                        let ext = twitter_image_ext(&url);
                        slides.push(RawTwitterSlide::Photo { url, ext });
                    }
                }
            } else if kind == "video" || kind == "gif" {
                if let Some((h, url)) = best_mp4_from_video_node(item) {
                    if seen_urls.insert(url.to_string()) {
                        let thumb = item["thumbnail_url"].as_str().map(str::to_string);
                        let duration = item["duration"].as_f64();
                        slides.push(RawTwitterSlide::Video { url, height: h, thumb, duration });
                    }
                }
            }
        }
    }

    if slides.is_empty() {
        if let Some(photos) = tweet.pointer("/media/photos").and_then(Value::as_array) {
            for item in photos {
                if let Some(url) = item["url"].as_str().and_then(|s| Url::parse(s).ok()).filter(twitter_cdn) {
                    if seen_urls.insert(url.to_string()) {
                        let ext = twitter_image_ext(&url);
                        slides.push(RawTwitterSlide::Photo { url, ext });
                    }
                }
            }
        }
        if let Some(videos) = tweet.pointer("/media/videos").and_then(Value::as_array) {
            for item in videos {
                if let Some((h, url)) = best_mp4_from_video_node(item) {
                    if seen_urls.insert(url.to_string()) {
                        let thumb = item["thumbnail_url"].as_str().map(str::to_string);
                        let duration = item["duration"].as_f64();
                        slides.push(RawTwitterSlide::Video { url, height: h, thumb, duration });
                    }
                }
            }
        }
    }

    if slides.is_empty() {
        if let Some(details) = syn["mediaDetails"].as_array() {
            for detail in details {
                let kind = detail["type"].as_str().unwrap_or("").to_ascii_lowercase();
                if kind == "photo" {
                    if let Some(url) = detail["media_url_https"]
                        .as_str()
                        .and_then(|s| Url::parse(s).ok())
                        .filter(twitter_cdn)
                    {
                        if seen_urls.insert(url.to_string()) {
                            let ext = twitter_image_ext(&url);
                            slides.push(RawTwitterSlide::Photo { url, ext });
                        }
                    }
                } else if detail["video_info"]["variants"].is_array() {
                    if let Some((h, url)) = best_mp4_from_video_node(detail) {
                        if seen_urls.insert(url.to_string()) {
                            let thumb = detail["media_url_https"].as_str().map(str::to_string);
                            let duration = detail["video_info"]["duration_millis"]
                                .as_f64()
                                .map(|ms| ms / 1000.0);
                            slides.push(RawTwitterSlide::Video { url, height: h, thumb, duration });
                        }
                    }
                }
            }
        }
    }

    let photo_count = slides.iter().filter(|s| matches!(s, RawTwitterSlide::Photo { .. })).count();
    let video_count = slides.len().saturating_sub(photo_count);
    // 只有含照片（纯图集或图片+视频混排）或多条视频合集时才启用多模态逐项选择；单视频保留清晰度切换
    if photo_count == 0 && video_count <= 1 {
        return None;
    }

    let is_mixed = photo_count > 0 && video_count > 0;
    let mut variants = Vec::with_capacity(slides.len());
    let mut item_meta = HashMap::new();
    let mut primary_thumb = String::new();

    for (idx, slide) in slides.into_iter().enumerate() {
        let n = idx + 1;
        match slide {
            RawTwitterSlide::Photo { url, ext } => {
                let url_str = url.to_string();
                if primary_thumb.is_empty() {
                    primary_thumb = url_str.clone();
                }
                let id = format!("image_{n}");
                let label = if is_mixed {
                    format!("第 {n} 项 · 照片")
                } else {
                    format!("第 {n} 张")
                };
                item_meta.insert(
                    id.clone(),
                    NativeMediaItemMeta {
                        thumbnail: Some(url_str.clone()),
                        duration_secs: None,
                    },
                );
                variants.push(NativeStreamVariant {
                    id,
                    label,
                    height: 0,
                    is_audio_only: false,
                    ext,
                    estimated_bytes: None,
                    source: NativeStreamSource::DirectHttp {
                        url: url_str,
                        referer: "https://x.com/".into(),
                        user_agent: DESKTOP_CHROME_UA.into(),
                        cookie_header: None,
                    },
                });
            }
            RawTwitterSlide::Video { url, height, thumb, duration } => {
                if primary_thumb.is_empty() {
                    if let Some(ref t) = thumb {
                        primary_thumb = t.clone();
                    }
                }
                let id = format!("slide_video_{n}");
                let res_tag = if height > 0 { format!(" · {height}p") } else { String::new() };
                let label = format!("第 {n} 项 · 视频{res_tag}");
                item_meta.insert(
                    id.clone(),
                    NativeMediaItemMeta {
                        thumbnail: thumb,
                        duration_secs: duration,
                    },
                );
                variants.push(NativeStreamVariant {
                    id,
                    label,
                    height: height.max(720),
                    is_audio_only: false,
                    ext: "mp4".into(),
                    estimated_bytes: None,
                    source: NativeStreamSource::DirectHttp {
                        url: url.into(),
                        referer: "https://x.com/".into(),
                        user_agent: DESKTOP_CHROME_UA.into(),
                        cookie_header: None,
                    },
                });
            }
        }
    }

    Some((variants, item_meta, primary_thumb))
}

fn resolve(page: &str, id: &str, fx: &Value, syn: &Value) -> Result<CachedNativeMedia, String> {
    let explicit_video_index = Url::parse(page)
        .ok()
        .and_then(|p| {
            p.path()
                .split_once("/video/")?
                .1
                .trim_end_matches('/')
                .parse::<usize>()
                .ok()
        });
    let tweet = &fx["tweet"];

    if explicit_video_index.is_none() {
        if let Some((variants, item_meta, primary_thumb)) = collect_mixed_twitter_media(fx, syn) {
            let title = tweet["text"]
                .as_str()
                .or_else(|| syn["text"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(80).collect::<String>().replace('\n', " "))
                .unwrap_or_else(|| format!("X_Media_{id}"));
            return Ok(CachedNativeMedia {
                clean_url: page.into(),
                title,
                uploader: tweet["author"]["name"]
                    .as_str()
                    .or_else(|| syn["user"]["name"].as_str())
                    .unwrap_or_default()
                    .into(),
                thumbnail_url: primary_thumb,
                duration_secs: None,
                extractor: "X (Twitter)".into(),
                is_overseas: true,
                variants,
                item_meta,
                caption_source: None,
                cached_at: Instant::now(),
            });
        }
    }

    let index = explicit_video_index.unwrap_or(1).saturating_sub(1);
    let fx_video = &tweet["media"]["videos"][index];
    let detail = syn["mediaDetails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["video_info"]["variants"].is_array())
        .nth(index)
        .unwrap_or(&Value::Null);
    let vi = &detail["video_info"];
    let mut variants = BTreeMap::<u32, (u64, Url)>::new();
    let mut masters = Vec::new();
    let mut direct = Vec::new();
    for data in [fx_video, vi, detail] {
        for field in [
            "subtitles",
            "captions",
            "caption_tracks",
            "subtitles_url",
            "caption_url",
        ] {
            collect_tracks(&data[field], "und", &mut direct, 0);
        }
    }
    for data in [fx_video, vi] {
        for v in data["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(data["formats"].as_array().into_iter().flatten())
            .chain(std::iter::once(data))
        {
            let Some(url) = v["url"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .filter(twitter_cdn)
            else {
                continue;
            };
            let mime = v["content_type"]
                .as_str()
                .or_else(|| v["container"].as_str())
                .or_else(|| v["type"].as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let path = url.path().to_ascii_lowercase();
            if mime.contains("mpegurl") || path.ends_with(".m3u8") {
                if !masters.contains(&url) && masters.len() < 3 {
                    masters.push(url)
                }
            } else if mime.contains("vtt") || path.ends_with(".vtt") || path.ends_with(".srt") {
                collect_tracks(v, "und", &mut direct, 0);
            } else if matches!(mime.as_str(), "video/mp4" | "mp4") || path.ends_with(".mp4") {
                let br = v["bitrate"]
                    .as_u64()
                    .or_else(|| v["bit_rate"].as_u64())
                    .unwrap_or_default();
                let h = edge(&url, v).unwrap_or(0);
                if variants.get(&h).is_none_or(|(old, _)| br > *old) {
                    variants.insert(h, (br, url));
                }
            }
        }
    }
    if variants.is_empty() {
        return Err("未找到该视频的可用 MP4 源".into());
    }
    let variants = variants
        .into_iter()
        .rev()
        .map(|(height, (_, url))| NativeStreamVariant {
            id: if height == 0 {
                "source".into()
            } else {
                height.to_string()
            },
            label: if height == 0 {
                "原始文件".into()
            } else {
                format!("{height}p")
            },
            height,
            is_audio_only: false,
            ext: "mp4".into(),
            estimated_bytes: None,
            source: NativeStreamSource::DirectHttp {
                url: url.into(),
                referer: "https://x.com/".into(),
                user_agent: DESKTOP_CHROME_UA.into(),
                cookie_header: None,
            },
        })
        .collect();
    let title = tweet["text"]
        .as_str()
        .or_else(|| syn["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(80).collect::<String>().replace('\n', " "))
        .unwrap_or_else(|| format!("X_Video_{id}"));
    Ok(CachedNativeMedia {
        clean_url: page.into(),
        title,
        uploader: tweet["author"]["name"]
            .as_str()
            .or_else(|| syn["user"]["name"].as_str())
            .unwrap_or_default()
            .into(),
        thumbnail_url: fx_video["thumbnail_url"]
            .as_str()
            .or_else(|| detail["media_url_https"].as_str())
            .unwrap_or_default()
            .into(),
        duration_secs: fx_video["duration"]
            .as_f64()
            .or_else(|| vi["duration_millis"].as_f64().map(|ms| ms / 1000.0)),
        extractor: "X (Twitter)".into(),
        is_overseas: true,
        variants,
        item_meta: std::collections::HashMap::new(),
        caption_source: Some(CaptionSource::Twitter { direct, masters }),
        cached_at: Instant::now(),
    })
}

#[cfg(test)]
#[path = "twitter_media_test.rs"]
mod tests;
