use super::*;
use serde_json::json;

#[test]
fn test_pc_bug_020_x_merges_sources_by_actual_resolution_then_bitrate() {
    let fx = json!({"tweet":{"media":{"videos":[{"url":"https://video.twimg.com/vid/1920x1080/full.mp4",
        "variants":[{"content_type":"video/mp4","url":"https://video.twimg.com/vid/640x360/demo.mp4","bitrate":300000}],
        "subtitles":[{"language":"en","url":"https://video.twimg.com/en.vtt"}]}]}}});
    let syn = json!({"mediaDetails":[{"video_info":{"variants":[
        {"url":"https://video.twimg.com/vid/1280x720/low.mp4","bitrate":400000},
        {"url":"https://video.twimg.com/vid/1280x720/high.mp4","bitrate":900000},
        {"url":"http://127.0.0.1/vid/7680x4320/bad.mp4","bitrate":9000000},
        {"url":"https://video.twimg.com/index.m3u8","content_type":"application/x-mpegURL"}]}}]});
    let m = resolve(
        "https://x.com/i/status/1234567890123",
        "1234567890123",
        &fx,
        &syn,
    )
    .unwrap();
    assert_eq!(
        m.variants.iter().map(|v| v.height).collect::<Vec<_>>(),
        [1080, 720, 360]
    );
    let best = super::super::select_variant_for_spec(
        &m,
        super::super::VideoIngestSpec::HdVideoMp4,
        "best",
    )
    .unwrap();
    assert!(
        matches!(&best.source,NativeStreamSource::DirectHttp{url,..} if url.ends_with("full.mp4"))
    );
    assert!(
        matches!(&m.variants[1].source,NativeStreamSource::DirectHttp{url,..} if url.ends_with("high.mp4"))
    );
    let Some(CaptionSource::Twitter { direct, masters }) = m.caption_source else {
        panic!("missing X captions")
    };
    assert_eq!(direct[0].url.as_ref().unwrap().path(), "/en.vtt");
    assert_eq!(masters[0].path(), "/index.m3u8");
}

#[test]
fn test_pc_bug_020_x_multiple_videos_keep_the_selected_media() {
    let fx = json!({"tweet":{"media":{"videos":[
        {"url":"https://video.twimg.com/vid/3840x2160/wrong.mp4"},
        {"url":"https://video.twimg.com/vid/720x1280/right.mp4"}
    ]}}});
    let m = resolve(
        "https://x.com/i/status/1234567890123/video/2",
        "1234567890123",
        &fx,
        &Value::Null,
    )
    .unwrap();
    assert_eq!(m.variants.len(), 1);
    assert_eq!(m.variants[0].height, 720);
    assert!(
        matches!(m.caption_source,Some(CaptionSource::Twitter{direct,masters}) if direct.is_empty() && masters.is_empty())
    );
    assert!(resolve(
        "https://x.com/i/status/1234567890123/video/3",
        "1234567890123",
        &fx,
        &Value::Null
    )
    .is_err());
}

#[test]
fn test_pc_bug_020_x_reads_formats_when_variants_are_incomplete() {
    let fx = json!({"tweet":{"media":{"videos":[{
        "variants":[{"url":"https://video.twimg.com/vid/480x270/mobile.mp4"}],
        "formats":[{"container":"mp4","url":"https://video.twimg.com/vid/1280x720/original","bitrate":2176000}]
    }]}}});
    let m = resolve(
        "https://x.com/i/status/1234567890123",
        "1234567890123",
        &fx,
        &Value::Null,
    )
    .unwrap();
    assert_eq!(m.variants[0].height, 720);
    assert_eq!(m.variants[1].height, 270);
}
