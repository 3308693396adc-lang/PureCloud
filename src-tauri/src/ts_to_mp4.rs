//! PC-BUG-016：纯 Rust 零外部依赖 MPEG-TS (H.264/AVC + AAC ADTS) → Faststart MP4 无损重封装器，
//! 以及跨平台（Windows + Android）零依赖头尾轻量媒体时长探测器。
//!
//! 设计目标：
//! 1. 彻底根治 YouTube 等站点 HLS 返回 MPEG-TS（无 `#EXT-X-MAP`）时直接首尾拼接为 `.mp4`
//!    导致缺少 `moov`/`stss`/`mvhd`、进度条显示 `--:--` 且无法拖动的问题；
//! 2. 流式写临时 `mdat` 盘文件（仅将轻量帧元数据表留在内存），手机端处理数百 MB~数 GB 视频低内存零 OOM；
//! 3. 产出标准 Faststart ISO-BMFF MP4（`ftyp` + `moov` + `mdat`），带精确 `mvhd`/`tkhd`/`mdhd` 时长、
//!    `stts`、`ctts`（完整支持 B 帧）、`stss`（IDR 关键帧表）与 `co64`（64 位大文件偏移）；
//! 4. 为存量已入盘的旧 `.ts`-in-`.mp4` 及无索引分片 MP4 提供毫秒级头尾字节时长探测。

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const MOVIE_TIMESCALE: u32 = 90_000;
const PTS_WRAP_MODULO: u64 = 1u64 << 33;
const PTS_WRAP_HALF: u64 = 1u64 << 32;

const AAC_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

#[derive(Debug, Clone, PartialEq)]
pub enum RemuxOutcome {
    /// 已成功无损转封装为标准 Faststart MP4
    Remuxed {
        output_bytes: u64,
        duration_secs: f64,
        video_frames: usize,
        audio_frames: usize,
        width: u32,
        height: u32,
    },
    /// 输入非 H.264/AAC MPEG-TS（例如已是标准 MP4/fMP4 或特殊编码），安全跳过保留原文件
    Skipped(String),
}

#[derive(Debug, Clone)]
struct VideoSampleMeta {
    mdat_offset: u64,
    size: u32,
    dts: u64,
    pts: u64,
    is_sync: bool,
}

#[derive(Debug, Clone)]
struct AudioSampleMeta {
    mdat_offset: u64,
    size: u32,
    pts: u64,
}

#[derive(Debug, Clone)]
struct AudioConfig {
    sample_rate: u32,
    channels: u16,
    asc: [u8; 2],
}

struct PtsUnwrapper {
    last_raw: Option<u64>,
    wrap_count: u64,
}

impl PtsUnwrapper {
    fn new() -> Self {
        Self {
            last_raw: None,
            wrap_count: 0,
        }
    }

    fn unwrap(&mut self, raw: u64) -> u64 {
        let masked = raw & (PTS_WRAP_MODULO - 1);
        if let Some(prev) = self.last_raw {
            if prev > masked && (prev - masked) > PTS_WRAP_HALF {
                self.wrap_count = self.wrap_count.saturating_add(1);
            } else if masked > prev && (masked - prev) > PTS_WRAP_HALF && self.wrap_count > 0 {
                // B 帧轻微回退跨过 33-bit 边界
                return (self.wrap_count - 1) * PTS_WRAP_MODULO + masked;
            }
        }
        self.last_raw = Some(masked);
        self.wrap_count * PTS_WRAP_MODULO + masked
    }
}

/// 检查前 4 KiB 中是否有连续三个间距为 188 字节的 MPEG-TS 包头。
pub fn find_ts_sync_offset(buf: &[u8]) -> Option<usize> {
    let trailing_header = TS_PACKET_SIZE * 2 + 3;
    let limit = buf.len().saturating_sub(trailing_header).min(4096);
    (0..limit).find(|&offset| {
        (0..3).all(|packet| {
            let start = offset + packet * TS_PACKET_SIZE;
            buf[start] == TS_SYNC_BYTE && buf[start + 3] & 0x30 != 0
        })
    })
}

/// 将合并后的本地 MPEG-TS 文件无损重封装为标准 Faststart MP4（`ftyp` + `moov` + `mdat`）。
/// 若输入不是 H.264/AAC MPEG-TS，返回 `Ok(RemuxOutcome::Skipped(..))` 且不触碰原文件。
pub fn remux_ts_file_to_faststart_mp4(
    input_path: &Path,
    output_path: &Path,
) -> Result<RemuxOutcome, String> {
    // 1. 头部探测：非 MPEG-TS 直接安全跳过
    let sync_offset = {
        let mut probe_f = File::open(input_path).map_err(|e| format!("打开待封装文件失败: {e}"))?;
        let mut probe_buf = vec![0u8; 4096];
        let n = probe_f
            .read(&mut probe_buf)
            .map_err(|e| format!("读取待封装文件头失败: {e}"))?;
        let Some(off) = find_ts_sync_offset(&probe_buf[..n]) else {
            return Ok(RemuxOutcome::Skipped("输入不是 MPEG-TS 流".to_string()));
        };
        off
    };

    let mdat_tmp_path = output_path.with_extension("mdat.tmp");
    let _ = std::fs::remove_file(&mdat_tmp_path);

    let res = remux_ts_inner(input_path, sync_offset, &mdat_tmp_path, output_path);
    let _ = std::fs::remove_file(&mdat_tmp_path);
    res
}

struct DemuxState {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_pes_buf: Vec<u8>,
    audio_pes_buf: Vec<u8>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    audio_cfg: Option<AudioConfig>,
    video_samples: Vec<VideoSampleMeta>,
    audio_samples: Vec<AudioSampleMeta>,
    video_dts_unwrapper: PtsUnwrapper,
    video_pts_unwrapper: PtsUnwrapper,
    audio_pts_unwrapper: PtsUnwrapper,
    mdat_written: u64,
}

impl DemuxState {
    fn new() -> Self {
        Self {
            pmt_pid: None,
            video_pid: None,
            audio_pid: None,
            video_pes_buf: Vec::with_capacity(256 * 1024),
            audio_pes_buf: Vec::with_capacity(32 * 1024),
            sps: None,
            pps: None,
            audio_cfg: None,
            video_samples: Vec::new(),
            audio_samples: Vec::new(),
            video_dts_unwrapper: PtsUnwrapper::new(),
            video_pts_unwrapper: PtsUnwrapper::new(),
            audio_pts_unwrapper: PtsUnwrapper::new(),
            mdat_written: 0,
        }
    }

    fn flush_video_pes(&mut self, mdat_writer: &mut BufWriter<File>) -> Result<(), String> {
        if self.video_pes_buf.len() < 9 {
            self.video_pes_buf.clear();
            return Ok(());
        }
        let Some((pts_raw, dts_raw, payload_start)) = parse_pes_header(&self.video_pes_buf) else {
            self.video_pes_buf.clear();
            return Ok(());
        };
        let payload = &self.video_pes_buf[payload_start..];
        if payload.is_empty() {
            self.video_pes_buf.clear();
            return Ok(());
        }

        let Some(raw_pts) = pts_raw else {
            self.video_pes_buf.clear();
            return Ok(());
        };
        let raw_dts = dts_raw.unwrap_or(raw_pts);
        let dts = self.video_dts_unwrapper.unwrap(raw_dts);
        let pts = self.video_pts_unwrapper.unwrap(raw_pts);

        let mut avcc_sample = Vec::with_capacity(payload.len() + 32);
        let mut is_sync = false;
        let mut has_vcl = false;

        for nalu in iter_annexb_nalus(payload) {
            if nalu.is_empty() {
                continue;
            }
            let nal_type = nalu[0] & 0x1F;
            match nal_type {
                7 => {
                    if self.sps.is_none() {
                        self.sps = Some(nalu.to_vec());
                    }
                    continue;
                }
                8 => {
                    if self.pps.is_none() {
                        self.pps = Some(nalu.to_vec());
                    }
                    continue;
                }
                9 => {
                    // Access Unit Delimiter 在 ISO-BMFF MP4 中非必需，省略可减少开销
                    continue;
                }
                5 => {
                    is_sync = true;
                    has_vcl = true;
                }
                1..=4 => {
                    has_vcl = true;
                }
                _ => {}
            }
            let nalu_len = u32::try_from(nalu.len()).map_err(|_| "视频 NALU 体积超限")?;
            avcc_sample.extend_from_slice(&nalu_len.to_be_bytes());
            avcc_sample.extend_from_slice(nalu);
        }

        self.video_pes_buf.clear();
        if !has_vcl || avcc_sample.is_empty() {
            return Ok(());
        }

        let offset = self.mdat_written;
        let sample_size = u32::try_from(avcc_sample.len()).map_err(|_| "单帧视频体积超限")?;
        mdat_writer
            .write_all(&avcc_sample)
            .map_err(|e| format!("写入视频 mdat 失败: {e}"))?;
        self.mdat_written += u64::from(sample_size);

        self.video_samples.push(VideoSampleMeta {
            mdat_offset: offset,
            size: sample_size,
            dts,
            pts,
            is_sync,
        });
        Ok(())
    }

    fn flush_audio_pes(&mut self, mdat_writer: &mut BufWriter<File>) -> Result<(), String> {
        if self.audio_pes_buf.len() < 9 {
            self.audio_pes_buf.clear();
            return Ok(());
        }
        let Some((pts_raw, _dts_raw, payload_start)) = parse_pes_header(&self.audio_pes_buf) else {
            self.audio_pes_buf.clear();
            return Ok(());
        };
        let payload = &self.audio_pes_buf[payload_start..];
        if payload.len() < 7 {
            self.audio_pes_buf.clear();
            return Ok(());
        }

        let base_pts = pts_raw.map(|p| self.audio_pts_unwrapper.unwrap(p)).unwrap_or_else(|| {
            self.audio_samples.last().map(|s| s.pts).unwrap_or(0)
        });

        let mut pos = 0usize;
        let mut frame_idx = 0u64;
        while pos + 7 <= payload.len() {
            // 对齐 ADTS 同步字 0xFFF
            if payload[pos] != 0xFF || (payload[pos + 1] & 0xF0) != 0xF0 {
                pos += 1;
                continue;
            }
            let protection_absent = (payload[pos + 1] & 0x01) != 0;
            let header_len = if protection_absent { 7usize } else { 9usize };
            let profile = ((payload[pos + 2] >> 6) & 0x03) + 1;
            let sf_idx = (payload[pos + 2] >> 2) & 0x0F;
            let ch_cfg = ((payload[pos + 2] & 0x01) << 2) | ((payload[pos + 3] >> 6) & 0x03);
            let frame_len = (((payload[pos + 3] as usize) & 0x03) << 11)
                | ((payload[pos + 4] as usize) << 3)
                | ((payload[pos + 5] as usize) >> 5);

            if frame_len <= header_len || pos + frame_len > payload.len() {
                break;
            }
            let Some(&sample_rate) = AAC_SAMPLE_RATES.get(sf_idx as usize) else {
                pos += 1;
                continue;
            };
            if self.audio_cfg.is_none() {
                let asc0 = (profile << 3) | (sf_idx >> 1);
                let asc1 = ((sf_idx & 0x01) << 7) | (ch_cfg << 3);
                self.audio_cfg = Some(AudioConfig {
                    sample_rate,
                    channels: if ch_cfg == 0 { 2 } else { u16::from(ch_cfg) },
                    asc: [asc0, asc1],
                });
            }

            let raw_aac = &payload[pos + header_len..pos + frame_len];
            let offset = self.mdat_written;
            let size = raw_aac.len() as u32;
            mdat_writer
                .write_all(raw_aac)
                .map_err(|e| format!("写入音频 mdat 失败: {e}"))?;
            self.mdat_written += u64::from(size);

            let frame_pts = base_pts + (frame_idx * 1024 * u64::from(MOVIE_TIMESCALE)) / u64::from(sample_rate);
            self.audio_samples.push(AudioSampleMeta {
                mdat_offset: offset,
                size,
                pts: frame_pts,
            });
            frame_idx += 1;
            pos += frame_len;
        }

        self.audio_pes_buf.clear();
        Ok(())
    }
}

fn remux_ts_inner(
    input_path: &Path,
    sync_offset: usize,
    mdat_tmp_path: &Path,
    output_path: &Path,
) -> Result<RemuxOutcome, String> {
    let in_file = File::open(input_path).map_err(|e| format!("打开 TS 输入失败: {e}"))?;
    let mut reader = BufReader::with_capacity(256 * 1024, in_file);
    if sync_offset > 0 {
        let mut skip = vec![0u8; sync_offset];
        reader
            .read_exact(&mut skip)
            .map_err(|e| format!("跳过 TS 同步前缀失败: {e}"))?;
    }

    let mdat_file =
        File::create(mdat_tmp_path).map_err(|e| format!("创建临时 mdat 缓冲失败: {e}"))?;
    let mut mdat_writer = BufWriter::with_capacity(256 * 1024, mdat_file);

    let mut state = DemuxState::new();
    let mut pkt = [0u8; TS_PACKET_SIZE];

    loop {
        match read_full_packet(&mut reader, &mut pkt) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => return Err(format!("读取 TS 包失败: {e}")),
        }

        if pkt[0] != TS_SYNC_BYTE {
            // 若分片拼接边界出现非对齐字节，尝试在包内重新同步，否则跳过
            continue;
        }

        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;

        if afc == 0 || afc == 2 {
            continue;
        }
        let payload_offset = if afc == 3 {
            let af_len = pkt[4] as usize;
            5 + af_len
        } else {
            4
        };
        if payload_offset >= TS_PACKET_SIZE {
            continue;
        }
        let payload = &pkt[payload_offset..];

        if pid == 0x0000 {
            if let Some(pmt) = parse_pat_pmt_pid(payload, pusi) {
                state.pmt_pid = Some(pmt);
            }
            continue;
        }

        if state.pmt_pid == Some(pid) {
            if let Some(streams) = parse_pmt_pids(payload, pusi) {
                let Some((video_pid, audio_pid)) = streams else {
                    return Ok(RemuxOutcome::Skipped("TS 含无法无损封装的音视频轨道".into()));
                };
                if state.video_pid.is_some()
                    && (state.video_pid != Some(video_pid) || state.audio_pid != audio_pid)
                {
                    return Ok(RemuxOutcome::Skipped("TS 分片之间的轨道布局发生变化".into()));
                }
                state.video_pid = Some(video_pid);
                state.audio_pid = audio_pid;
            }
            continue;
        }

        if state.video_pid == Some(pid) {
            if pusi && !state.video_pes_buf.is_empty() {
                state.flush_video_pes(&mut mdat_writer)?;
            }
            if pusi || !state.video_pes_buf.is_empty() {
                state.video_pes_buf.extend_from_slice(payload);
            }
        } else if state.audio_pid == Some(pid) {
            if pusi && !state.audio_pes_buf.is_empty() {
                state.flush_audio_pes(&mut mdat_writer)?;
            }
            if pusi || !state.audio_pes_buf.is_empty() {
                state.audio_pes_buf.extend_from_slice(payload);
            }
        }
    }

    // 冲刷流尾残余的最后一对音视频 PES 帧
    state.flush_video_pes(&mut mdat_writer)?;
    state.flush_audio_pes(&mut mdat_writer)?;
    mdat_writer
        .flush()
        .map_err(|e| format!("刷盘临时 mdat 失败: {e}"))?;
    drop(mdat_writer);

    let (Some(sps), Some(pps)) = (state.sps.as_deref(), state.pps.as_deref()) else {
        return Ok(RemuxOutcome::Skipped(
            "MPEG-TS 流未包含 H.264 SPS/PPS（可能是 HEVC 或非 H.264 编码）".to_string(),
        ));
    };
    if state.video_samples.is_empty() || state.mdat_written == 0 {
        return Ok(RemuxOutcome::Skipped("未解复用出有效 H.264 视频帧".to_string()));
    }
    if state.audio_pid.is_some() && state.audio_samples.is_empty() {
        return Ok(RemuxOutcome::Skipped("TS 已声明音轨，但没有可封装的 AAC 帧".into()));
    }

    let (width, height) = parse_h264_sps_dimensions(sps).unwrap_or((1920, 1080));
    let ftyp = build_ftyp_box();
    let mdat_header_size = 16u64; // 使用 64 位 largesize mdat 头，天然兼容 >4GB 视频

    // 先以 0 偏移构建 moov 得到其精确字节长度，再以真实 mdat 起始偏移二次生成最终 moov（co64 长度完全固定！）
    let moov_input = MoovBuildInput {
        video_samples: &state.video_samples,
        audio_samples: &state.audio_samples,
        sps,
        pps,
        width,
        height,
        audio_cfg: state.audio_cfg.as_ref(),
    };
    let (draft_moov, duration_secs) = build_moov_box(&moov_input, 0);
    let mdat_data_start = ftyp.len() as u64 + draft_moov.len() as u64 + mdat_header_size;
    let (final_moov, _) = build_moov_box(&moov_input, mdat_data_start);
    if final_moov.len() != draft_moov.len() {
        return Err("MP4 moov 偏移对齐长度不一致".to_string());
    }

    // 写出最终 Faststart MP4：`ftyp` + `moov` + 64-bit `mdat` + 流式拷贝临时 mdat 数据
    let out_file = File::create(output_path).map_err(|e| format!("创建目标 MP4 文件失败: {e}"))?;
    let mut out_writer = BufWriter::with_capacity(256 * 1024, out_file);
    out_writer
        .write_all(&ftyp)
        .map_err(|e| format!("写入 ftyp 失败: {e}"))?;
    out_writer
        .write_all(&final_moov)
        .map_err(|e| format!("写入 moov 失败: {e}"))?;

    let mdat_total_size = mdat_header_size + state.mdat_written;
    out_writer
        .write_all(&1u32.to_be_bytes())
        .map_err(|e| format!("写入 mdat 头失败: {e}"))?;
    out_writer
        .write_all(b"mdat")
        .map_err(|e| format!("写入 mdat 类型失败: {e}"))?;
    out_writer
        .write_all(&mdat_total_size.to_be_bytes())
        .map_err(|e| format!("写入 mdat 长度失败: {e}"))?;

    let mut mdat_reader = File::open(mdat_tmp_path).map_err(|e| format!("回读临时 mdat 失败: {e}"))?;
    std::io::copy(&mut mdat_reader, &mut out_writer)
        .map_err(|e| format!("写入 MP4 媒体载荷失败: {e}"))?;
    out_writer
        .flush()
        .map_err(|e| format!("刷盘最终 MP4 失败: {e}"))?;

    let output_bytes = mdat_data_start + state.mdat_written;
    Ok(RemuxOutcome::Remuxed {
        output_bytes,
        duration_secs,
        video_frames: state.video_samples.len(),
        audio_frames: state.audio_samples.len(),
        width,
        height,
    })
}

fn read_full_packet<R: Read>(reader: &mut R, buf: &mut [u8; TS_PACKET_SIZE]) -> std::io::Result<bool> {
    let mut filled = 0usize;
    while filled < TS_PACKET_SIZE {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    Ok(true)
}

fn parse_pat_pmt_pid(payload: &[u8], pusi: bool) -> Option<u16> {
    let mut off = 0usize;
    if pusi {
        let ptr = *payload.first()? as usize;
        off = 1 + ptr;
    }
    let sec = payload.get(off..)?;
    if sec.len() < 12 || sec[0] != 0x00 {
        return None;
    }
    let section_len = (((sec[1] as usize) & 0x0F) << 8) | (sec[2] as usize);
    let end = (3 + section_len).min(sec.len()).saturating_sub(4);
    let mut pos = 8usize;
    while pos + 4 <= end {
        let prog_num = ((sec[pos] as u16) << 8) | (sec[pos + 1] as u16);
        let pid = (((sec[pos + 2] as u16) & 0x1F) << 8) | (sec[pos + 3] as u16);
        if prog_num != 0 {
            return Some(pid);
        }
        pos += 4;
    }
    None
}

fn parse_pmt_pids(payload: &[u8], pusi: bool) -> Option<Option<(u16, Option<u16>)>> {
    if !pusi {
        return None;
    }
    let off = 1 + usize::from(*payload.first()?);
    let sec = payload.get(off..)?;
    if sec.len() < 16 || sec[0] != 0x02 {
        return None;
    }
    let section_len = (((sec[1] as usize) & 0x0F) << 8) | (sec[2] as usize);
    let prog_info_len = (((sec[10] as usize) & 0x0F) << 8) | (sec[11] as usize);
    let section_end = 3 + section_len;
    if section_end > sec.len() {
        return Some(None);
    }
    let end = section_end.saturating_sub(4);
    let mut pos = 12 + prog_info_len;
    let mut video_pid = None;
    let mut audio_pid = None;

    while pos + 5 <= end {
        let stream_type = sec[pos];
        let es_pid = (((sec[pos + 1] as u16) & 0x1F) << 8) | (sec[pos + 2] as u16);
        let es_info_len = (((sec[pos + 3] as usize) & 0x0F) << 8) | (sec[pos + 4] as usize);
        match stream_type {
            0x1B if video_pid.is_none() => video_pid = Some(es_pid),
            0x0F if audio_pid.is_none() => audio_pid = Some(es_pid),
            0x15 => {} // 定时 ID3 元数据
            _ => return Some(None),
        }
        pos += 5 + es_info_len;
    }
    if pos != end {
        return Some(None);
    }
    Some(video_pid.map(|pid| (pid, audio_pid)))
}

fn parse_pes_ts_33(b: &[u8]) -> Option<u64> {
    if b.len() < 5 {
        return None;
    }
    Some(
        ((u64::from(b[0] & 0x0E)) << 29)
            | (u64::from(b[1]) << 22)
            | ((u64::from(b[2] & 0xFE)) << 14)
            | (u64::from(b[3]) << 7)
            | (u64::from(b[4]) >> 1),
    )
}

fn parse_pes_header(buf: &[u8]) -> Option<(Option<u64>, Option<u64>, usize)> {
    if buf.len() < 9 || buf[0] != 0x00 || buf[1] != 0x00 || buf[2] != 0x01 {
        return None;
    }
    let flags = buf[7];
    let hdr_len = buf[8] as usize;
    let payload_start = 9 + hdr_len;
    if payload_start > buf.len() {
        return None;
    }
    let pts_dts_flags = (flags >> 6) & 0x03;
    let (pts, dts) = match pts_dts_flags {
        0b10 if hdr_len >= 5 => (parse_pes_ts_33(&buf[9..14]), None),
        0b11 if hdr_len >= 10 => (
            parse_pes_ts_33(&buf[9..14]),
            parse_pes_ts_33(&buf[14..19]),
        ),
        _ => (None, None),
    };
    Some((pts, dts, payload_start))
}

fn iter_annexb_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nalu_start = starts[idx].1;
        let nalu_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if nalu_start < nalu_end {
            out.push(&data[nalu_start..nalu_end]);
        }
    }
    out
}

// ============================================================================
// H.264 SPS 分辨率解析（含去防竞争字节与 Exp-Golomb 比特流解码）
// ============================================================================

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let b = *self.data.get(byte_idx)?;
        self.bit_pos += 1;
        Some(u32::from((b >> bit_idx) & 1))
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Some(val)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let val = ((ue + 1) / 2) as i32;
        if ue % 2 == 0 {
            Some(-val)
        } else {
            Some(val)
        }
    }
}

fn strip_emulation_prevention(nalu: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nalu.len());
    let mut i = 0usize;
    while i < nalu.len() {
        if i + 2 < nalu.len() && nalu[i] == 0 && nalu[i + 1] == 0 && nalu[i + 2] == 3 {
            out.push(0);
            out.push(0);
            i += 3;
        } else {
            out.push(nalu[i]);
            i += 1;
        }
    }
    out
}

fn parse_h264_sps_dimensions(sps_nalu: &[u8]) -> Option<(u32, u32)> {
    if sps_nalu.len() < 4 {
        return None;
    }
    let rbsp = strip_emulation_prevention(&sps_nalu[1..]);
    let mut br = BitReader::new(&rbsp);
    let profile_idc = br.read_bits(8)?;
    let _constraint_flags = br.read_bits(8)?;
    let _level_idc = br.read_bits(8)?;
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1u32;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134
    ) {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = br.read_bit()?;
        }
        let _bit_depth_luma = br.read_ue()?;
        let _bit_depth_chroma = br.read_ue()?;
        let _qpprime = br.read_bit()?;
        let seq_scaling_matrix_present = br.read_bit()?;
        if seq_scaling_matrix_present == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last_scale = 8i32;
                    let mut next_scale = 8i32;
                    for _ in 0..size {
                        if next_scale != 0 {
                            let delta = br.read_se()?;
                            next_scale = (last_scale + delta + 256) % 256;
                        }
                        if next_scale != 0 {
                            last_scale = next_scale;
                        }
                    }
                }
            }
        }
    }

    let _log2_max_frame_num = br.read_ue()?;
    let pic_order_cnt_type = br.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_poc = br.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order = br.read_bit()?;
        let _offset_non_ref = br.read_se()?;
        let _offset_top_bottom = br.read_se()?;
        let num_ref = br.read_ue()?;
        for _ in 0..num_ref {
            let _ = br.read_se()?;
        }
    }

    let _max_num_ref_frames = br.read_ue()?;
    let _gaps = br.read_bit()?;
    let pic_width_in_mbs_minus1 = br.read_ue()?;
    let pic_height_in_map_units_minus1 = br.read_ue()?;
    let frame_mbs_only_flag = br.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field = br.read_bit()?;
    }
    let _direct_8x8 = br.read_bit()?;
    let frame_cropping_flag = br.read_bit()?;
    let (crop_left, crop_right, crop_top, crop_bottom) = if frame_cropping_flag == 1 {
        (br.read_ue()?, br.read_ue()?, br.read_ue()?, br.read_ue()?)
    } else {
        (0, 0, 0, 0)
    };

    let (crop_unit_x, crop_unit_y) = match chroma_format_idc {
        0 => (1u32, 2 - frame_mbs_only_flag),
        1 => (2u32, 2 * (2 - frame_mbs_only_flag)),
        2 => (2u32, 2 - frame_mbs_only_flag),
        _ => (1u32, 2 - frame_mbs_only_flag),
    };

    let raw_w = (pic_width_in_mbs_minus1 + 1) * 16;
    let raw_h = (2 - frame_mbs_only_flag) * (pic_height_in_map_units_minus1 + 1) * 16;
    let width = raw_w.saturating_sub((crop_left + crop_right) * crop_unit_x);
    let height = raw_h.saturating_sub((crop_top + crop_bottom) * crop_unit_y);
    if width >= 16 && height >= 16 && width <= 16_384 && height <= 16_384 {
        Some((width, height))
    } else {
        None
    }
}

// ============================================================================
// ISO-BMFF MP4 Box 构造器
// ============================================================================

fn wrap_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let total = (8 + body.len()) as u32;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn wrap_full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(4 + body.len());
    let vf = (u32::from(version) << 24) | (flags & 0x00FF_FFFF);
    inner.extend_from_slice(&vf.to_be_bytes());
    inner.extend_from_slice(body);
    wrap_box(kind, &inner)
}

fn build_ftyp_box() -> Vec<u8> {
    let mut body = Vec::with_capacity(24);
    body.extend_from_slice(b"isom");
    body.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    body.extend_from_slice(b"isom");
    body.extend_from_slice(b"iso2");
    body.extend_from_slice(b"avc1");
    body.extend_from_slice(b"mp41");
    wrap_box(b"ftyp", &body)
}

fn build_unity_matrix() -> [u8; 36] {
    let mut m = [0u8; 36];
    m[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    m[16..20].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    m[32..36].copy_from_slice(&0x4000_0000u32.to_be_bytes());
    m
}

fn build_mvhd_box(movie_duration_90k: u64, next_track_id: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(112);
    // version 1 (64-bit times & duration)
    body.extend_from_slice(&0u64.to_be_bytes()); // creation_time
    body.extend_from_slice(&0u64.to_be_bytes()); // modification_time
    body.extend_from_slice(&MOVIE_TIMESCALE.to_be_bytes());
    body.extend_from_slice(&movie_duration_90k.to_be_bytes());
    body.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    body.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    body.extend_from_slice(&[0u8; 10]); // reserved
    body.extend_from_slice(&build_unity_matrix());
    body.extend_from_slice(&[0u8; 24]); // pre_defined
    body.extend_from_slice(&next_track_id.to_be_bytes());
    wrap_full_box(b"mvhd", 1, 0, &body)
}

fn build_tkhd_box(track_id: u32, duration_90k: u64, width: u32, height: u32, is_audio: bool) -> Vec<u8> {
    let mut body = Vec::with_capacity(96);
    body.extend_from_slice(&0u64.to_be_bytes()); // creation_time
    body.extend_from_slice(&0u64.to_be_bytes()); // modification_time
    body.extend_from_slice(&track_id.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes()); // reserved
    body.extend_from_slice(&duration_90k.to_be_bytes());
    body.extend_from_slice(&[0u8; 8]); // reserved
    body.extend_from_slice(&0u16.to_be_bytes()); // layer
    body.extend_from_slice(&(if is_audio { 1u16 } else { 0u16 }).to_be_bytes()); // alternate_group
    body.extend_from_slice(&(if is_audio { 0x0100u16 } else { 0u16 }).to_be_bytes()); // volume
    body.extend_from_slice(&0u16.to_be_bytes()); // reserved
    body.extend_from_slice(&build_unity_matrix());
    body.extend_from_slice(&(width << 16).to_be_bytes());
    body.extend_from_slice(&(height << 16).to_be_bytes());
    wrap_full_box(b"tkhd", 1, 0x0000_0003, &body)
}

fn build_mdhd_box(timescale: u32, duration: u64) -> Vec<u8> {
    let mut body = Vec::with_capacity(36);
    body.extend_from_slice(&0u64.to_be_bytes()); // creation_time
    body.extend_from_slice(&0u64.to_be_bytes()); // modification_time
    body.extend_from_slice(&timescale.to_be_bytes());
    body.extend_from_slice(&duration.to_be_bytes());
    body.extend_from_slice(&0x55C4u16.to_be_bytes()); // language: und
    body.extend_from_slice(&0u16.to_be_bytes());
    wrap_full_box(b"mdhd", 1, 0, &body)
}

fn build_hdlr_box(handler_type: &[u8; 4], name: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(24 + name.len() + 1);
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(handler_type);
    body.extend_from_slice(&[0u8; 12]);
    body.extend_from_slice(name);
    body.push(0);
    wrap_full_box(b"hdlr", 0, 0, &body)
}

fn build_dinf_box() -> Vec<u8> {
    let url_box = wrap_full_box(b"url ", 0, 1, &[]);
    let mut dref_body = Vec::with_capacity(4 + url_box.len());
    dref_body.extend_from_slice(&1u32.to_be_bytes());
    dref_body.extend_from_slice(&url_box);
    let dref = wrap_full_box(b"dref", 0, 0, &dref_body);
    wrap_box(b"dinf", &dref)
}

fn build_avcc_box(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(11 + sps.len() + pps.len());
    body.push(1); // configurationVersion
    body.push(*sps.get(1).unwrap_or(&100)); // AVCProfileIndication
    body.push(*sps.get(2).unwrap_or(&0)); // profile_compatibility
    body.push(*sps.get(3).unwrap_or(&40)); // AVCLevelIndication
    body.push(0xFF); // 4-byte NAL length size
    body.push(0xE1); // 1 SPS
    body.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    body.extend_from_slice(sps);
    body.push(1); // 1 PPS
    body.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    body.extend_from_slice(pps);
    wrap_box(b"avcC", &body)
}

fn build_video_stsd_box(width: u32, height: u32, sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let avcc = build_avcc_box(sps, pps);
    let mut avc1_body = Vec::with_capacity(78 + avcc.len());
    avc1_body.extend_from_slice(&[0u8; 6]); // reserved
    avc1_body.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1_body.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    avc1_body.extend_from_slice(&(width as u16).to_be_bytes());
    avc1_body.extend_from_slice(&(height as u16).to_be_bytes());
    avc1_body.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution 72 dpi
    avc1_body.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution 72 dpi
    avc1_body.extend_from_slice(&0u32.to_be_bytes());
    avc1_body.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1_body.extend_from_slice(&[0u8; 32]); // compressorname
    avc1_body.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    avc1_body.extend_from_slice(&(-1i16).to_be_bytes());
    avc1_body.extend_from_slice(&avcc);
    let avc1 = wrap_box(b"avc1", &avc1_body);

    let mut stsd_body = Vec::with_capacity(4 + avc1.len());
    stsd_body.extend_from_slice(&1u32.to_be_bytes());
    stsd_body.extend_from_slice(&avc1);
    wrap_full_box(b"stsd", 0, 0, &stsd_body)
}

fn build_esds_box(asc: [u8; 2]) -> Vec<u8> {
    let mut body = Vec::with_capacity(32);
    // ES_Descriptor (tag 0x03, len 25)
    body.extend_from_slice(&[0x03, 25, 0x00, 0x02, 0x00]);
    // DecoderConfigDescriptor (tag 0x04, len 17)
    body.extend_from_slice(&[0x04, 17, 0x40, 0x15, 0x00, 0x00, 0x00]);
    body.extend_from_slice(&128_000u32.to_be_bytes()); // maxBitrate
    body.extend_from_slice(&128_000u32.to_be_bytes()); // avgBitrate
    // DecoderSpecificInfo (tag 0x05, len 2)
    body.extend_from_slice(&[0x05, 2, asc[0], asc[1]]);
    // SLConfigDescriptor (tag 0x06, len 1, predefined 0x02)
    body.extend_from_slice(&[0x06, 1, 0x02]);
    wrap_full_box(b"esds", 0, 0, &body)
}

fn build_audio_stsd_box(cfg: &AudioConfig) -> Vec<u8> {
    let esds = build_esds_box(cfg.asc);
    let mut mp4a_body = Vec::with_capacity(28 + esds.len());
    mp4a_body.extend_from_slice(&[0u8; 6]);
    mp4a_body.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    mp4a_body.extend_from_slice(&[0u8; 8]); // reserved
    mp4a_body.extend_from_slice(&cfg.channels.to_be_bytes());
    mp4a_body.extend_from_slice(&16u16.to_be_bytes()); // sampleSize
    mp4a_body.extend_from_slice(&0u32.to_be_bytes());
    mp4a_body.extend_from_slice(&(cfg.sample_rate << 16).to_be_bytes());
    mp4a_body.extend_from_slice(&esds);
    let mp4a = wrap_box(b"mp4a", &mp4a_body);

    let mut stsd_body = Vec::with_capacity(4 + mp4a.len());
    stsd_body.extend_from_slice(&1u32.to_be_bytes());
    stsd_body.extend_from_slice(&mp4a);
    wrap_full_box(b"stsd", 0, 0, &stsd_body)
}

fn build_stts_box(deltas: &[u32]) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in deltas {
        if let Some(last) = runs.last_mut().filter(|(_, prev_d)| *prev_d == d) {
            last.0 += 1;
        } else {
            runs.push((1, d));
        }
    }
    let mut body = Vec::with_capacity(4 + runs.len() * 8);
    body.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (cnt, d) in runs {
        body.extend_from_slice(&cnt.to_be_bytes());
        body.extend_from_slice(&d.to_be_bytes());
    }
    wrap_full_box(b"stts", 0, 0, &body)
}

fn build_ctts_v1_box(offsets: &[i32]) -> Option<Vec<u8>> {
    if offsets.iter().all(|&v| v == 0) {
        return None;
    }
    let mut runs: Vec<(u32, i32)> = Vec::new();
    for &off in offsets {
        if let Some(last) = runs.last_mut().filter(|(_, prev)| *prev == off) {
            last.0 += 1;
        } else {
            runs.push((1, off));
        }
    }
    let mut body = Vec::with_capacity(4 + runs.len() * 8);
    body.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (cnt, off) in runs {
        body.extend_from_slice(&cnt.to_be_bytes());
        body.extend_from_slice(&off.to_be_bytes());
    }
    Some(wrap_full_box(b"ctts", 1, 0, &body))
}

fn build_stss_box(sync_indices_1based: &[u32]) -> Option<Vec<u8>> {
    if sync_indices_1based.is_empty() {
        return None;
    }
    let mut body = Vec::with_capacity(4 + sync_indices_1based.len() * 4);
    body.extend_from_slice(&(sync_indices_1based.len() as u32).to_be_bytes());
    for &idx in sync_indices_1based {
        body.extend_from_slice(&idx.to_be_bytes());
    }
    Some(wrap_full_box(b"stss", 0, 0, &body))
}

fn build_stsz_box(sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + sizes.len() * 4);
    body.extend_from_slice(&0u32.to_be_bytes()); // variable sample sizes
    body.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
    for &s in sizes {
        body.extend_from_slice(&s.to_be_bytes());
    }
    wrap_full_box(b"stsz", 0, 0, &body)
}

/// 将连续的 mdat 样本归并为 chunk（极大压缩 `co64` 与 `stsc` 大小）
fn build_stsc_and_co64(offsets_and_sizes: &[(u64, u32)], mdat_base: u64) -> (Vec<u8>, Vec<u8>) {
    let mut chunks: Vec<(u64, u32)> = Vec::new();
    let mut expected_next = 0u64;
    for &(rel_off, sz) in offsets_and_sizes {
        if let Some(last) = chunks.last_mut() {
            if rel_off == expected_next {
                last.1 += 1;
                expected_next = rel_off + u64::from(sz);
                continue;
            }
        }
        chunks.push((rel_off, 1));
        expected_next = rel_off + u64::from(sz);
    }

    let mut stsc_entries: Vec<(u32, u32)> = Vec::new();
    let mut prev_spc = 0u32;
    for (idx, &(_, spc)) in chunks.iter().enumerate() {
        if spc != prev_spc {
            stsc_entries.push(((idx + 1) as u32, spc));
            prev_spc = spc;
        }
    }

    let mut stsc_body = Vec::with_capacity(4 + stsc_entries.len() * 12);
    stsc_body.extend_from_slice(&(stsc_entries.len() as u32).to_be_bytes());
    for (first_chunk, spc) in stsc_entries {
        stsc_body.extend_from_slice(&first_chunk.to_be_bytes());
        stsc_body.extend_from_slice(&spc.to_be_bytes());
        stsc_body.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    }
    let stsc = wrap_full_box(b"stsc", 0, 0, &stsc_body);

    let mut co64_body = Vec::with_capacity(4 + chunks.len() * 8);
    co64_body.extend_from_slice(&(chunks.len() as u32).to_be_bytes());
    for (rel_off, _) in chunks {
        co64_body.extend_from_slice(&(mdat_base + rel_off).to_be_bytes());
    }
    let co64 = wrap_full_box(b"co64", 0, 0, &co64_body);
    (stsc, co64)
}

fn build_edts_box(segment_duration_90k: u64, media_time: i64, empty_lead_90k: u64) -> Option<Vec<u8>> {
    if empty_lead_90k == 0 && media_time == 0 {
        return None;
    }
    let mut entries: Vec<(u64, i64)> = Vec::new();
    if empty_lead_90k > 0 {
        entries.push((empty_lead_90k, -1));
    }
    entries.push((segment_duration_90k, media_time));

    let mut elst_body = Vec::with_capacity(4 + entries.len() * 20);
    elst_body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (dur, mtime) in entries {
        elst_body.extend_from_slice(&dur.to_be_bytes());
        elst_body.extend_from_slice(&mtime.to_be_bytes());
        elst_body.extend_from_slice(&1i16.to_be_bytes()); // media_rate_integer
        elst_body.extend_from_slice(&0i16.to_be_bytes()); // media_rate_fraction
    }
    let elst = wrap_full_box(b"elst", 1, 0, &elst_body);
    Some(wrap_box(b"edts", &elst))
}

struct MoovBuildInput<'a> {
    video_samples: &'a [VideoSampleMeta],
    audio_samples: &'a [AudioSampleMeta],
    sps: &'a [u8],
    pps: &'a [u8],
    width: u32,
    height: u32,
    audio_cfg: Option<&'a AudioConfig>,
}

fn build_moov_box(input: &MoovBuildInput<'_>, mdat_base: u64) -> (Vec<u8>, f64) {
    let MoovBuildInput {
        video_samples,
        audio_samples,
        sps,
        pps,
        width,
        height,
        audio_cfg,
    } = *input;
    // 1. 计算视频时间轴（以 90kHz 精确表示每帧 delta 与 B 帧 ctts）
    let mut video_deltas: Vec<u32> = Vec::with_capacity(video_samples.len());
    let mut video_ctts: Vec<i32> = Vec::with_capacity(video_samples.len());
    let mut video_syncs: Vec<u32> = Vec::new();
    let mut video_sizes: Vec<u32> = Vec::with_capacity(video_samples.len());
    let mut video_spans: Vec<(u64, u32)> = Vec::with_capacity(video_samples.len());

    let mut fallback_vdelta = 3000u32; // 默认 30fps (90000/30)
    for i in 0..video_samples.len() {
        let cur = &video_samples[i];
        let delta = if i + 1 < video_samples.len() {
            let diff = video_samples[i + 1].dts.saturating_sub(cur.dts);
            if (1..=90_000).contains(&diff) {
                fallback_vdelta = diff as u32;
                diff as u32
            } else {
                fallback_vdelta
            }
        } else {
            fallback_vdelta
        };
        video_deltas.push(delta);

        let cto = (cur.pts as i64 - cur.dts as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        video_ctts.push(cto);

        if cur.is_sync {
            video_syncs.push((i + 1) as u32);
        }
        video_sizes.push(cur.size);
        video_spans.push((cur.mdat_offset, cur.size));
    }

    let video_dur_90k: u64 = video_deltas.iter().map(|&d| u64::from(d)).sum();
    let first_video_pts = video_samples.first().map(|s| s.pts).unwrap_or(0);
    let first_video_dts = video_samples.first().map(|s| s.dts).unwrap_or(0);

    let has_audio = audio_cfg.is_some() && !audio_samples.is_empty();
    let first_audio_pts = audio_samples.first().map(|s| s.pts).unwrap_or(first_video_pts);
    let base_pts = if has_audio {
        first_video_pts.min(first_audio_pts)
    } else {
        first_video_pts
    };

    let video_lead = first_video_pts.saturating_sub(base_pts);
    let audio_lead = if has_audio {
        first_audio_pts.saturating_sub(base_pts)
    } else {
        0
    };

    let audio_dur_90k = if let Some(cfg) = audio_cfg.filter(|_| has_audio) {
        let total_pcm = audio_samples.len() as u64 * 1024;
        (total_pcm * u64::from(MOVIE_TIMESCALE)) / u64::from(cfg.sample_rate)
    } else {
        0
    };

    let movie_dur_90k = (video_dur_90k + video_lead).max(audio_dur_90k + audio_lead);
    let next_track_id = if has_audio { 3 } else { 2 };

    // 2. 构建 Video trak
    let v_tkhd = build_tkhd_box(1, video_dur_90k + video_lead, width, height, false);
    let v_media_time = (first_video_pts as i64 - first_video_dts as i64).max(0);
    let v_edts = build_edts_box(video_dur_90k, v_media_time, video_lead);
    let v_mdhd = build_mdhd_box(MOVIE_TIMESCALE, video_dur_90k);
    let v_hdlr = build_hdlr_box(b"vide", b"VideoHandler");
    let vmhd = wrap_full_box(b"vmhd", 0, 1, &[0u8; 8]);
    let dinf = build_dinf_box();
    let v_stsd = build_video_stsd_box(width, height, sps, pps);
    let v_stts = build_stts_box(&video_deltas);
    let v_ctts = build_ctts_v1_box(&video_ctts);
    let v_stss = build_stss_box(&video_syncs);
    let (v_stsc, v_co64) = build_stsc_and_co64(&video_spans, mdat_base);
    let v_stsz = build_stsz_box(&video_sizes);

    let mut v_stbl_body = Vec::new();
    v_stbl_body.extend_from_slice(&v_stsd);
    v_stbl_body.extend_from_slice(&v_stts);
    if let Some(ref ctts) = v_ctts {
        v_stbl_body.extend_from_slice(ctts);
    }
    if let Some(ref stss) = v_stss {
        v_stbl_body.extend_from_slice(stss);
    }
    v_stbl_body.extend_from_slice(&v_stsc);
    v_stbl_body.extend_from_slice(&v_stsz);
    v_stbl_body.extend_from_slice(&v_co64);
    let v_stbl = wrap_box(b"stbl", &v_stbl_body);

    let mut v_minf_body = Vec::new();
    v_minf_body.extend_from_slice(&vmhd);
    v_minf_body.extend_from_slice(&dinf);
    v_minf_body.extend_from_slice(&v_stbl);
    let v_minf = wrap_box(b"minf", &v_minf_body);

    let mut v_mdia_body = Vec::new();
    v_mdia_body.extend_from_slice(&v_mdhd);
    v_mdia_body.extend_from_slice(&v_hdlr);
    v_mdia_body.extend_from_slice(&v_minf);
    let v_mdia = wrap_box(b"mdia", &v_mdia_body);

    let mut v_trak_body = Vec::new();
    v_trak_body.extend_from_slice(&v_tkhd);
    if let Some(ref edts) = v_edts {
        v_trak_body.extend_from_slice(edts);
    }
    v_trak_body.extend_from_slice(&v_mdia);
    let v_trak = wrap_box(b"trak", &v_trak_body);

    // 3. 构建 Audio trak（若存在 AAC 音频流）
    let a_trak_opt = if let Some(cfg) = audio_cfg.filter(|_| has_audio) {
        let a_tkhd = build_tkhd_box(2, audio_dur_90k + audio_lead, 0, 0, true);
        let a_edts = build_edts_box(audio_dur_90k, 0, audio_lead);
        let a_dur_samples = audio_samples.len() as u64 * 1024;
        let a_mdhd = build_mdhd_box(cfg.sample_rate, a_dur_samples);
        let a_hdlr = build_hdlr_box(b"soun", b"SoundHandler");
        let smhd = wrap_full_box(b"smhd", 0, 0, &[0u8; 4]);
        let a_dinf = build_dinf_box();
        let a_stsd = build_audio_stsd_box(cfg);
        // 所有 AAC-LC 帧均固定 1024 PCM samples，stts 仅需 1 条记录！
        let mut a_stts_body = Vec::with_capacity(12);
        a_stts_body.extend_from_slice(&1u32.to_be_bytes());
        a_stts_body.extend_from_slice(&(audio_samples.len() as u32).to_be_bytes());
        a_stts_body.extend_from_slice(&1024u32.to_be_bytes());
        let a_stts = wrap_full_box(b"stts", 0, 0, &a_stts_body);

        let a_sizes: Vec<u32> = audio_samples.iter().map(|s| s.size).collect();
        let a_spans: Vec<(u64, u32)> = audio_samples
            .iter()
            .map(|s| (s.mdat_offset, s.size))
            .collect();
        let (a_stsc, a_co64) = build_stsc_and_co64(&a_spans, mdat_base);
        let a_stsz = build_stsz_box(&a_sizes);

        let mut a_stbl_body = Vec::new();
        a_stbl_body.extend_from_slice(&a_stsd);
        a_stbl_body.extend_from_slice(&a_stts);
        a_stbl_body.extend_from_slice(&a_stsc);
        a_stbl_body.extend_from_slice(&a_stsz);
        a_stbl_body.extend_from_slice(&a_co64);
        let a_stbl = wrap_box(b"stbl", &a_stbl_body);

        let mut a_minf_body = Vec::new();
        a_minf_body.extend_from_slice(&smhd);
        a_minf_body.extend_from_slice(&a_dinf);
        a_minf_body.extend_from_slice(&a_stbl);
        let a_minf = wrap_box(b"minf", &a_minf_body);

        let mut a_mdia_body = Vec::new();
        a_mdia_body.extend_from_slice(&a_mdhd);
        a_mdia_body.extend_from_slice(&a_hdlr);
        a_mdia_body.extend_from_slice(&a_minf);
        let a_mdia = wrap_box(b"mdia", &a_mdia_body);

        let mut a_trak_body = Vec::new();
        a_trak_body.extend_from_slice(&a_tkhd);
        if let Some(ref edts) = a_edts {
            a_trak_body.extend_from_slice(edts);
        }
        a_trak_body.extend_from_slice(&a_mdia);
        Some(wrap_box(b"trak", &a_trak_body))
    } else {
        None
    };

    let mvhd = build_mvhd_box(movie_dur_90k, next_track_id);
    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&mvhd);
    moov_body.extend_from_slice(&v_trak);
    if let Some(ref a_trak) = a_trak_opt {
        moov_body.extend_from_slice(a_trak);
    }
    let duration_secs = movie_dur_90k as f64 / f64::from(MOVIE_TIMESCALE);
    (wrap_box(b"moov", &moov_body), duration_secs)
}

// ============================================================================
// 跨平台纯 Rust 轻量头尾时长探测器（同时兼容存量 .ts-in-.mp4、标准 MP4、fMP4）
// ============================================================================

/// 从文件的头段字节 `head` 与尾段字节 `tail` 中毫秒级提取精确视频总时长（秒）。
/// 零 FFprobe 依赖，Windows 与 Android 端统一生效：
/// - 存量拼接 `.ts`（如旧版 Android 下载上传的 YouTube 1080P 视频）：解析首尾 PCR / PES PTS 差值；
/// - 标准 MP4（moov 在头或尾）与 fMP4（含 `sidx` / `mehd` / `mvhd`）：直接解析精确时长。
pub fn probe_media_duration_from_head_tail(head: &[u8], tail: &[u8]) -> Option<f64> {
    if head.len() < 16 {
        return None;
    }

    // 1. 优先尝试解析 MP4 / fMP4 容器（head 或 tail 中可能含 moov / sidx / mehd）
    if let Some(dur) = probe_mp4_duration_in_slice(head) {
        if dur.is_finite() && dur > 0.1 {
            return Some(dur);
        }
    }
    if !tail.is_empty() {
        if let Some(dur) = probe_mp4_duration_in_slice(tail) {
            if dur.is_finite() && dur > 0.1 {
                return Some(dur);
            }
        }
    }

    // 2. 检测是否为存量 MPEG-TS（含伪装成 `.mp4` 扩展名的拼接 TS 流）
    // 同类时间戳相减（优先首尾 PES PTS 差值，其次首尾 PCR 差值），避免 PCR 与 PTS 混减引入 muxdelay 偏差
    if !tail.is_empty() && find_ts_sync_offset(head).is_some() {
        let (first_pcr, first_pts) = find_first_ts_pcr_and_pts_90k(head);
        let (last_pcr, last_pts) = find_last_ts_pcr_and_pts_90k(tail);
        let pair = match (first_pts, last_pts) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => match (first_pcr, last_pcr) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            },
        };
        let (first_ts, last_ts) = pair?;
        let diff = if last_ts >= first_ts {
            last_ts - first_ts
        } else if (first_ts - last_ts) > PTS_WRAP_HALF {
            // 33-bit 回绕
            PTS_WRAP_MODULO - first_ts + last_ts
        } else {
            return None;
        };
        let secs = diff as f64 / f64::from(MOVIE_TIMESCALE);
        if secs.is_finite() && secs >= 0.5 && secs <= 86_400.0 * 7.0 {
            return Some(secs);
        }
    }

    None
}

fn read_be_u32(b: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))
}

fn read_be_u64(b: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(..8)?.try_into().ok()?))
}

fn probe_mp4_duration_in_slice(buf: &[u8]) -> Option<f64> {
    // 尝试按顶层 box 顺序遍历（若为 head 切片）
    if let Some(dur) = scan_mp4_boxes_for_duration(buf) {
        return Some(dur);
    }
    // 若为 tail 切片（未必从 box 边界开始），定向搜索 `mvhd` / `mehd` / `sidx` 特征
    for i in 0..buf.len().saturating_sub(28) {
        if &buf[i + 4..i + 8] == b"mvhd" {
            let size = read_be_u32(&buf[i..])? as usize;
            if (100..=120).contains(&size) && i + size <= buf.len() {
                if let Some(d) = parse_mvhd_duration(&buf[i + 8..i + size]) {
                    return Some(d);
                }
            }
        }
    }
    None
}

fn scan_mp4_boxes_for_duration(buf: &[u8]) -> Option<f64> {
    let mut pos = 0usize;
    let mut mvhd_timescale = 0u32;
    let mut best_dur: Option<f64> = None;

    while pos + 8 <= buf.len() {
        let raw_size = read_be_u32(&buf[pos..])?;
        let kind = &buf[pos + 4..pos + 8];
        let (size, hdr) = match raw_size {
            0 => (buf.len() - pos, 8usize),
            1 => {
                let large = usize::try_from(read_be_u64(&buf[pos + 8..])?).ok()?;
                (large, 16usize)
            }
            n => (n as usize, 8usize),
        };
        if size < hdr || pos + size > buf.len() {
            // 可能是被截断的 moov/mdat；若为 moov 尝试向内部扫描已完整读入的子 box
            if kind == b"moov" {
                if let Some(d) = scan_moov_children(&buf[pos + hdr..], &mut mvhd_timescale) {
                    return Some(d);
                }
            }
            break;
        }
        let body = &buf[pos + hdr..pos + size];
        if kind == b"moov" {
            if let Some(d) = scan_moov_children(body, &mut mvhd_timescale) {
                best_dur = Some(d);
            }
        } else if kind == b"sidx" {
            if let Some(d) = parse_sidx_total_duration(body) {
                if best_dur.is_none_or(|prev| d > prev) {
                    best_dur = Some(d);
                }
            }
        }
        pos += size;
    }
    best_dur
}

fn scan_moov_children(moov_body: &[u8], out_timescale: &mut u32) -> Option<f64> {
    let mut pos = 0usize;
    let mut best: Option<f64> = None;
    while pos + 8 <= moov_body.len() {
        let raw_size = read_be_u32(&moov_body[pos..])?;
        let kind = &moov_body[pos + 4..pos + 8];
        let (size, hdr) = match raw_size {
            0 => (moov_body.len() - pos, 8usize),
            1 => (usize::try_from(read_be_u64(&moov_body[pos + 8..])?).ok()?, 16usize),
            n => (n as usize, 8usize),
        };
        if size < hdr || pos + size > moov_body.len() {
            break;
        }
        let body = &moov_body[pos + hdr..pos + size];
        if kind == b"mvhd" {
            if let Some((ts, dur)) = parse_mvhd_timescale_and_duration(body) {
                *out_timescale = ts;
                if dur > 0.1 {
                    best = Some(dur);
                }
            }
        } else if kind == b"mvex" && *out_timescale > 0 {
            if let Some(fdur) = parse_mvex_mehd_duration(body, *out_timescale) {
                if best.is_none_or(|prev| fdur > prev) {
                    best = Some(fdur);
                }
            }
        }
        pos += size;
    }
    best
}

fn parse_mvhd_timescale_and_duration(body: &[u8]) -> Option<(u32, f64)> {
    let version = *body.first()?;
    let (ts, dur) = match version {
        0 => {
            let ts = read_be_u32(body.get(12..16)?)?;
            let d = u64::from(read_be_u32(body.get(16..20)?)?);
            (ts, d)
        }
        1 => {
            let ts = read_be_u32(body.get(20..24)?)?;
            let d = read_be_u64(body.get(24..32)?)?;
            (ts, d)
        }
        _ => return None,
    };
    if ts == 0 {
        return None;
    }
    let secs = if dur == u64::from(u32::MAX) || dur == u64::MAX {
        0.0
    } else {
        dur as f64 / f64::from(ts)
    };
    Some((ts, secs))
}

fn parse_mvhd_duration(body: &[u8]) -> Option<f64> {
    let (_, secs) = parse_mvhd_timescale_and_duration(body)?;
    (secs > 0.1 && secs <= 86_400.0 * 7.0).then_some(secs)
}

fn parse_mvex_mehd_duration(mvex_body: &[u8], mvhd_timescale: u32) -> Option<f64> {
    let mut pos = 0usize;
    while pos + 8 <= mvex_body.len() {
        let size = read_be_u32(&mvex_body[pos..])? as usize;
        let kind = &mvex_body[pos + 4..pos + 8];
        if size < 8 || pos + size > mvex_body.len() {
            break;
        }
        if kind == b"mehd" {
            let body = &mvex_body[pos + 8..pos + size];
            let ver = *body.first()?;
            let fdur = match ver {
                0 => u64::from(read_be_u32(body.get(4..8)?)?),
                1 => read_be_u64(body.get(4..12)?)?,
                _ => return None,
            };
            if fdur > 0 && fdur != u64::MAX {
                let secs = fdur as f64 / f64::from(mvhd_timescale);
                if secs > 0.1 {
                    return Some(secs);
                }
            }
        }
        pos += size;
    }
    None
}

fn parse_sidx_total_duration(body: &[u8]) -> Option<f64> {
    let version = *body.first()?;
    let timescale = read_be_u32(body.get(8..12)?)?;
    if timescale == 0 {
        return None;
    }
    let count_off = if version == 0 { 22usize } else { 30usize };
    let ref_count = u16::from_be_bytes(body.get(count_off..count_off + 2)?.try_into().ok()?) as usize;
    let mut pos = count_off + 2;
    let mut total_ticks = 0u64;
    for _ in 0..ref_count {
        if pos + 12 > body.len() {
            break;
        }
        let subseg_dur = read_be_u32(&body[pos + 4..pos + 8])?;
        total_ticks = total_ticks.saturating_add(u64::from(subseg_dur));
        pos += 12;
    }
    if total_ticks == 0 {
        return None;
    }
    let secs = total_ticks as f64 / f64::from(timescale);
    (secs > 0.1).then_some(secs)
}

fn extract_ts_packet_pcr_and_pts_90k(pkt: &[u8]) -> (Option<u64>, Option<u64>) {
    if pkt.len() != TS_PACKET_SIZE || pkt[0] != TS_SYNC_BYTE {
        return (None, None);
    }
    let afc = (pkt[3] >> 4) & 0x03;
    let mut pcr_opt = None;
    let mut pts_opt = None;
    if matches!(afc, 2 | 3) {
        let af_len = pkt[4] as usize;
        if af_len >= 7 && (pkt[5] & 0x10) != 0 {
            let pcr = (u64::from(pkt[6]) << 25)
                | (u64::from(pkt[7]) << 17)
                | (u64::from(pkt[8]) << 9)
                | (u64::from(pkt[9]) << 1)
                | (u64::from(pkt[10]) >> 7);
            pcr_opt = Some(pcr);
        }
    }
    let pusi = (pkt[1] & 0x40) != 0;
    if pusi && matches!(afc, 1 | 3) {
        let payload_off = if afc == 3 {
            5 + (pkt[4] as usize)
        } else {
            4
        };
        if let Some(payload) = pkt.get(payload_off..) {
            if let Some((Some(pts), _, _)) = parse_pes_header(payload) {
                pts_opt = Some(pts);
            }
        }
    }
    (pcr_opt, pts_opt)
}

fn find_first_ts_pcr_and_pts_90k(buf: &[u8]) -> (Option<u64>, Option<u64>) {
    let Some(start) = find_ts_sync_offset(buf) else {
        return (None, None);
    };
    let mut first_pcr = None;
    let mut first_pts = None;
    let mut pos = start;
    while pos + TS_PACKET_SIZE <= buf.len() {
        if buf[pos] == TS_SYNC_BYTE {
            let (pcr, pts) = extract_ts_packet_pcr_and_pts_90k(&buf[pos..pos + TS_PACKET_SIZE]);
            if first_pcr.is_none() {
                first_pcr = pcr;
            }
            if first_pts.is_none() {
                first_pts = pts;
            }
            if first_pcr.is_some() && first_pts.is_some() {
                break;
            }
            pos += TS_PACKET_SIZE;
        } else {
            pos += 1;
        }
    }
    (first_pcr, first_pts)
}

fn find_last_ts_pcr_and_pts_90k(buf: &[u8]) -> (Option<u64>, Option<u64>) {
    if buf.len() < TS_PACKET_SIZE * 3 {
        return (None, None);
    }
    // 从尾部逆向寻找对齐的 TS 包（验证前两包同样 0x47 对齐）
    let mut anchor = None;
    for end_start in (TS_PACKET_SIZE * 2..=buf.len() - TS_PACKET_SIZE).rev() {
        if buf[end_start] == TS_SYNC_BYTE
            && buf[end_start - TS_PACKET_SIZE] == TS_SYNC_BYTE
            && buf[end_start - TS_PACKET_SIZE * 2] == TS_SYNC_BYTE
        {
            anchor = Some(end_start);
            break;
        }
    }
    let Some(mut pos) = anchor else {
        return (None, None);
    };
    let mut last_pcr = None;
    let mut last_pts = None;
    loop {
        let (pcr, pts) = extract_ts_packet_pcr_and_pts_90k(&buf[pos..pos + TS_PACKET_SIZE]);
        if last_pcr.is_none() {
            last_pcr = pcr;
        }
        if last_pts.is_none() {
            last_pts = pts;
        }
        if last_pcr.is_some() && last_pts.is_some() {
            break;
        }
        if pos < TS_PACKET_SIZE {
            break;
        }
        pos -= TS_PACKET_SIZE;
    }
    (last_pcr, last_pts)
}
