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

#[test]
fn test_pc_bug_033_x_mixed_photos_and_video() {
    let fx = json!({
        "tweet": {
            "text": "2张照片加1个视频混排推文",
            "author": { "name": "Tester" },
            "media": {
                "all": [
                    { "type": "photo", "url": "https://pbs.twimg.com/media/pic1.jpg" },
                    { "type": "photo", "url": "https://pbs.twimg.com/media/pic2.png" },
                    {
                        "type": "video",
                        "thumbnail_url": "https://pbs.twimg.com/media/vid_thumb.jpg",
                        "duration": 9.5,
                        "variants": [
                            { "content_type": "video/mp4", "url": "https://video.twimg.com/vid/640x360/low.mp4", "bitrate": 300000 },
                            { "content_type": "video/mp4", "url": "https://video.twimg.com/vid/1280x720/hd.mp4", "bitrate": 1500000 }
                        ]
                    }
                ]
            }
        }
    });
    let m = resolve(
        "https://x.com/user/status/1888888888888",
        "1888888888888",
        &fx,
        &Value::Null,
    )
    .expect("mixed tweet should resolve");

    let ids: Vec<&str> = m.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, vec!["image_1", "image_2", "slide_video_3"]);
    assert_eq!(m.variants[1].ext, "png");
    assert_eq!(m.variants[2].height, 720);
    assert_eq!(
        m.item_meta.get("slide_video_3").and_then(|meta| meta.duration_secs),
        Some(9.5)
    );
    let chosen_img = super::super::select_variant_for_spec(
        &m,
        super::super::VideoIngestSpec::Image,
        "image_1",
    )
    .expect("photo selectable");
    assert_eq!(chosen_img.id, "image_1");
    let chosen_vid = super::super::select_variant_for_spec(
        &m,
        super::super::VideoIngestSpec::HdVideoMp4,
        "slide_video_3",
    )
    .expect("video selectable");
    assert!(matches!(
        chosen_vid.source,
        NativeStreamSource::DirectHttp { ref url, .. } if url.ends_with("/hd.mp4")
    ));
}
