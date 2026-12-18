use serde::{Deserialize, Serialize};

const SIDX_HEADER: usize = 32;
const SIDX_ENTRY: usize = 12;
const TIMESCALE: u32 = 1_000_000;
const MAX_REFERENCE_BYTES: u64 = 0x7fff_ffff;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HlsMp4Index {
    pub(crate) offset: u64,
    track_id: u32,
    pub(crate) sizes: Vec<u64>,
}

impl HlsMp4Index {
    pub(crate) fn from_init(init: &[u8], durations: &[Option<u32>]) -> Option<Self> {
        if durations.is_empty()
            || durations.len() > u16::MAX as usize
            || durations.iter().any(Option::is_none)
        {
            return None;
        }
        let moov = children(init).find(|(kind, _)| kind == b"moov")?.1;
        children(moov).find(|(kind, _)| kind == b"mvex")?;
        let track_id = children(moov)
            .filter(|(kind, _)| kind == b"trak")
            .find_map(|(_, track)| {
                let mdia = children(track).find(|(kind, _)| kind == b"mdia")?.1;
                let hdlr = children(mdia).find(|(kind, _)| kind == b"hdlr")?.1;
                if hdlr.get(8..12)? != b"vide" {
                    return None;
                }
                let tkhd = children(track).find(|(kind, _)| kind == b"tkhd")?.1;
                let id_offset = match *tkhd.first()? {
                    0 => 12,
                    1 => 20,
                    _ => return None,
                };
                read_u32(tkhd.get(id_offset..)?).filter(|id| *id != 0)
            })?;
        Some(Self {
            offset: init.len() as u64,
            track_id,
            sizes: Vec::with_capacity(durations.len()),
        })
    }

    pub(crate) fn reservation(count: usize) -> Vec<u8> {
        let size = SIDX_HEADER + SIDX_ENTRY * count;
        let mut bytes = vec![0; size];
        bytes[..4].copy_from_slice(&(size as u32).to_be_bytes());
        bytes[4..8].copy_from_slice(b"free");
        bytes
    }

    pub(crate) fn matches_checkpoint(&self, count: usize, next: usize, bytes: u64) -> bool {
        self.sizes.len() == next
            && self
                .offset
                .checked_add((SIDX_HEADER + SIDX_ENTRY * count) as u64)
                .and_then(|start| {
                    self.sizes
                        .iter()
                        .try_fold(start, |sum, size| sum.checked_add(*size))
                })
                == Some(bytes)
    }

    pub(crate) fn encode(&self, durations: &[Option<u32>]) -> Option<Vec<u8>> {
        let count = u16::try_from(durations.len()).ok()?;
        if count == 0 || self.sizes.len() != durations.len() {
            return None;
        }
        let size = SIDX_HEADER + SIDX_ENTRY * durations.len();
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(&(size as u32).to_be_bytes());
        bytes.extend_from_slice(b"sidx");
        bytes.extend_from_slice(&0u32.to_be_bytes()); // Version and flags.
        bytes.extend_from_slice(&self.track_id.to_be_bytes());
        bytes.extend_from_slice(&TIMESCALE.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes()); // Presentation starts at zero.
        bytes.extend_from_slice(&0u32.to_be_bytes()); // First segment immediately follows the index.
        bytes.extend_from_slice(&0u16.to_be_bytes());
        bytes.extend_from_slice(&count.to_be_bytes());
        for (&size, &duration) in self.sizes.iter().zip(durations) {
            if !(1..=MAX_REFERENCE_BYTES).contains(&size) {
                return None;
            }
            bytes.extend_from_slice(&(size as u32).to_be_bytes());
            bytes.extend_from_slice(&duration?.to_be_bytes());
            bytes.extend_from_slice(&0u32.to_be_bytes()); // SAP type is unknown.
        }
        Some(bytes)
    }
}

pub(crate) fn duration_micros(text: &str) -> Option<u32> {
    let micros = (text.trim().parse::<f64>().ok()? * f64::from(TIMESCALE)).round();
    (1.0..=f64::from(u32::MAX))
        .contains(&micros)
        .then_some(micros as u32)
}

/// PC-BUG-016：将 fMP4 HLS 的总分片时长同步回写至初始化段 `moov -> mvhd` 与 `moov -> mvex -> mehd`，
/// 确保仅读取 `mvhd`/`mehd` 的播放器（含部分 WebView/Android 解析路径）也能秒读精确总时长。
pub(crate) fn patch_fmp4_init_duration(init: &mut [u8], durations: &[Option<u32>]) -> bool {
    let total_us: u64 = durations
        .iter()
        .filter_map(|d| d.map(u64::from))
        .sum();
    if total_us == 0 {
        return false;
    }
    let Some((moov_start, moov_end)) = find_box_range(init, 0, init.len(), b"moov") else {
        return false;
    };
    let mut patched = false;
    let mut mvhd_timescale = 0u32;

    if let Some((mvhd_start, mvhd_end)) = find_box_range(init, moov_start, moov_end, b"mvhd") {
        let body = &mut init[mvhd_start..mvhd_end];
        if let Some(&ver) = body.first() {
            if ver == 0 && body.len() >= 20 {
                if let Some(ts) = read_u32(&body[12..16]).filter(|&t| t > 0) {
                    mvhd_timescale = ts;
                    let ticks = ((u128::from(total_us) * u128::from(ts) + 500_000) / 1_000_000)
                        .min(u128::from(u32::MAX - 1)) as u32;
                    body[16..20].copy_from_slice(&ticks.to_be_bytes());
                    patched = true;
                }
            } else if ver == 1 && body.len() >= 32 {
                if let Some(ts) = read_u32(&body[20..24]).filter(|&t| t > 0) {
                    mvhd_timescale = ts;
                    let ticks = ((u128::from(total_us) * u128::from(ts) + 500_000) / 1_000_000)
                        .min(u128::from(u64::MAX - 1)) as u64;
                    body[24..32].copy_from_slice(&ticks.to_be_bytes());
                    patched = true;
                }
            }
        }
    }

    if mvhd_timescale > 0 {
        if let Some((mvex_start, mvex_end)) = find_box_range(init, moov_start, moov_end, b"mvex") {
            if let Some((mehd_start, mehd_end)) =
                find_box_range(init, mvex_start, mvex_end, b"mehd")
            {
                let body = &mut init[mehd_start..mehd_end];
                if let Some(&ver) = body.first() {
                    if ver == 0 && body.len() >= 8 {
                        let ticks = ((u128::from(total_us) * u128::from(mvhd_timescale) + 500_000)
                            / 1_000_000)
                            .min(u128::from(u32::MAX - 1)) as u32;
                        body[4..8].copy_from_slice(&ticks.to_be_bytes());
                        patched = true;
                    } else if ver == 1 && body.len() >= 12 {
                        let ticks = ((u128::from(total_us) * u128::from(mvhd_timescale) + 500_000)
                            / 1_000_000)
                            .min(u128::from(u64::MAX - 1)) as u64;
                        body[4..12].copy_from_slice(&ticks.to_be_bytes());
                        patched = true;
                    }
                }
            }
        }
    }

    patched
}

fn find_box_range(buf: &[u8], start: usize, end: usize, target: &[u8; 4]) -> Option<(usize, usize)> {
    let mut pos = start;
    while pos + 8 <= end {
        let size = read_u32(buf.get(pos..pos + 4)?)?;
        let kind = buf.get(pos + 4..pos + 8)?;
        let (box_size, header) = match size {
            0 => (end - pos, 8usize),
            1 => (
                usize::try_from(u64::from_be_bytes(buf.get(pos + 8..pos + 16)?.try_into().ok()?))
                    .ok()?,
                16usize,
            ),
            n => (n as usize, 8usize),
        };
        if box_size < header || pos + box_size > end {
            return None;
        }
        if kind == target {
            return Some((pos + header, pos + box_size));
        }
        pos += box_size;
    }
    None
}

fn read_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?))
}

fn children(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let kind = bytes.get(4..8)?;
        let size = read_u32(bytes)?;
        let (size, header) = match size {
            0 => (bytes.len(), 8),
            1 => (
                usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?,
                16,
            ),
            n => (n as usize, 8),
        };
        let payload = bytes.get(header..size)?;
        bytes = bytes.get(size..)?;
        Some((kind, payload))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(data);
        bytes
    }

    #[test]
    fn indexes_fragmented_video_at_the_exact_playback_offsets() {
        let mut tkhd = [0; 16];
        tkhd[12..].copy_from_slice(&7u32.to_be_bytes());
        let track = [
            atom(b"tkhd", &tkhd),
            atom(b"mdia", &atom(b"hdlr", b"\0\0\0\0\0\0\0\0vide")),
        ]
        .concat();
        let init = atom(
            b"moov",
            &[atom(b"trak", &track), atom(b"mvex", &[])].concat(),
        );
        let durations = [duration_micros("4.004"), duration_micros("1.25")];
        let mut index = HlsMp4Index::from_init(&init, &durations).unwrap();
        let reservation = HlsMp4Index::reservation(durations.len());
        index.sizes = vec![2048, 3072];
        let total_size = (init.len() + reservation.len() + 2048 + 3072) as u64;
        let encoded = index.encode(&durations).unwrap();
        assert_eq!(&reservation[4..8], b"free");
        assert_eq!(&encoded[4..8], b"sidx");
        assert_eq!(encoded.len(), reservation.len());
        assert_eq!(index.offset, init.len() as u64);
        assert!(index.matches_checkpoint(2, 2, total_size));
        assert!(!index.matches_checkpoint(2, 2, total_size - 1));
        assert_eq!(read_u32(&encoded[12..]), Some(7));
        assert_eq!(read_u32(&encoded[16..]), Some(1_000_000));
        assert_eq!(read_u32(&encoded[32..]), Some(2048));
        assert_eq!(read_u32(&encoded[36..]), Some(4_004_000));
        assert_eq!(read_u32(&encoded[44..]), Some(3072));
        assert_eq!(read_u32(&encoded[48..]), Some(1_250_000));
    }

    #[test]
    fn rejects_unindexed_or_partial_metadata() {
        assert!(HlsMp4Index::from_init(b"not an mp4", &[Some(1)]).is_none());
        assert_eq!(duration_micros("NaN"), None);
        assert_eq!(duration_micros("0"), None);
        let index = HlsMp4Index {
            offset: 8,
            track_id: 1,
            sizes: vec![MAX_REFERENCE_BYTES + 1],
        };
        assert!(index.encode(&[Some(1)]).is_none());
    }
}
