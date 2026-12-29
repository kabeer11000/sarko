//! WebM (Matroska subset, https://www.webmproject.org/docs/container/) parsing for Media Source
//! Extensions: the codec configuration of an init segment (EBML header, Segment, Info, Tracks)
//! and the frames of each Cluster. Pure parsing like fmp4.rs: mse.rs feeds it the appended
//! bytes (its segment parser loop walks the top-level elements), mft.rs decodes the frames.
//! YouTube serves VP9 video and Opus audio this way (MSE byte stream format for WebM).
// ponytail: no lacing (WebM muxers do not lace VP9/AV1/Opus); a laced block is skipped.

use super::fmp4::{Codec, Init, Sample};

pub const EBML: u32 = 0x1A45_DFA3;
pub const SEGMENT: u32 = 0x1853_8067;
pub const INFO: u32 = 0x1549_A966;
pub const TRACKS: u32 = 0x1654_AE6B;
pub const CLUSTER: u32 = 0x1F43_B675;
const TIMECODE_SCALE: u32 = 0x2A_D7B1;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const DEFAULT_DURATION: u32 = 0x23_E383;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;
const CLUSTER_TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const BLOCK_ADDITIONS: u32 = 0x75A1;
const BLOCK_MORE: u32 = 0xA6;
const BLOCK_ADDITIONAL: u32 = 0xA5;
const BLOCK_ADD_ID: u32 = 0xEE;
const ALPHA_MODE: u32 = 0x53C0;
const REFERENCE_BLOCK: u32 = 0xFB;
/// Children a Cluster of unknown size may hold; any other element ends it.
const CLUSTER_CHILDREN: [u32; 6] = [CLUSTER_TIMECODE, SIMPLE_BLOCK, BLOCK_GROUP, 0xA7, 0xAB, 0xEC];

/// An element size of all ones: unknown (live streams, MSE media segments).
pub const UNKNOWN: u64 = u64::MAX;

/// An element ID at `b[0..]`: (id with its length marker, byte length).
pub fn id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    let n = first.leading_zeros() as usize + 1;
    if n > 4 || b.len() < n {
        return None;
    }
    Some((b[..n].iter().fold(0u32, |a, &x| a << 8 | x as u32), n))
}

/// An element data size at `b[0..]`: (size, byte length); `UNKNOWN` when all value bits are 1.
pub fn size(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    let n = first.leading_zeros() as usize + 1;
    if n > 8 || b.len() < n {
        return None;
    }
    let mask = if n == 8 { 0 } else { 0xFFu8 >> n };
    let mut v = (first & mask) as u64;
    let mut ones = first & mask == mask;
    for &x in &b[1..n] {
        v = v << 8 | x as u64;
        ones &= x == 0xFF;
    }
    Some((if ones { UNKNOWN } else { v }, n))
}

/// The elements of a master element's payload: (id, payload, offset of the element in `b`).
pub fn children(b: &[u8]) -> impl Iterator<Item = (u32, &[u8], usize)> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let (eid, il) = id(b.get(i..)?)?;
        let (sz, sl) = size(b.get(i + il..)?)?;
        let start = i + il + sl;
        let end = if sz == UNKNOWN { b.len() } else { start.checked_add(sz as usize)? };
        let item = (eid, b.get(start..end)?, i);
        i = end;
        Some(item)
    })
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |a, &x| a << 8 | x as u64)
}

fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f32::from_be_bytes(b.try_into().unwrap_or([0; 4])) as f64,
        8 => f64::from_be_bytes(b.try_into().unwrap_or([0; 8])),
        _ => 0.0,
    }
}

/// TimecodeScale of an Info element (ns per timecode tick; default 1 ms).
pub fn timecode_scale(info: &[u8]) -> u64 {
    children(info).find(|c| c.0 == TIMECODE_SCALE).map_or(1_000_000, |c| uint(c.1)).max(1)
}

/// The Tracks payload of the file starting with `b`, if a video track there has AlphaMode 1.
pub fn alpha_tracks(b: &[u8]) -> Option<&[u8]> {
    let mut i = 0;
    loop {
        let (eid, il) = id(b.get(i..)?)?;
        let (sz, sl) = size(b.get(i + il..)?)?;
        let start = i + il + sl;
        if eid == SEGMENT {
            i = start; // enter
            continue;
        }
        let end = start.checked_add(usize::try_from(sz).ok()?)?;
        if eid == TRACKS {
            let tracks = b.get(start..end)?;
            return has_alpha(tracks).then_some(tracks);
        }
        if eid == CLUSTER {
            return None;
        }
        i = end;
    }
}

/// A video track of a Tracks payload carries alpha in its block additions.
pub fn has_alpha(tracks: &[u8]) -> bool {
    children(tracks)
        .filter(|c| c.0 == TRACK_ENTRY)
        .flat_map(|c| children(c.1))
        .filter(|c| c.0 == VIDEO)
        .flat_map(|c| children(c.1))
        .any(|c| c.0 == ALPHA_MODE && uint(c.1) == 1)
}

/// The BlockAdditional with BlockAddID 1 (the default) of a BlockGroup payload.
fn additional(group: &[u8]) -> Option<&[u8]> {
    children(group).filter(|c| c.0 == BLOCK_ADDITIONS).flat_map(|c| children(c.1)).filter(|c| c.0 == BLOCK_MORE).find_map(|c| {
        if children(c.1).any(|m| m.0 == BLOCK_ADD_ID && uint(m.1) != 1) {
            return None;
        }
        children(c.1).find(|m| m.0 == BLOCK_ADDITIONAL).map(|m| m.1)
    })
}

/// The first decodable track of a Tracks element of the wanted kind (video or audio). The Init
/// times are in ns (`timescale` 1e9, `default_duration` in ns).
pub fn parse_tracks(tracks: &[u8], video: bool) -> Init {
    let mut first = None;
    for (_, entry, _) in children(tracks).filter(|c| c.0 == TRACK_ENTRY) {
        let mut number = 0;
        let mut kind = 0;
        let mut codec_id = String::new();
        let mut private: &[u8] = &[];
        let mut default_duration = 0u32;
        let (mut width, mut height, mut rate, mut channels) = (0, 0, 0.0, 1);
        for (eid, p, _) in children(entry) {
            match eid {
                TRACK_NUMBER => number = uint(p) as u32,
                TRACK_TYPE => kind = uint(p),
                CODEC_ID => codec_id = String::from_utf8_lossy(p).trim_end_matches('\0').to_string(),
                CODEC_PRIVATE => private = p,
                DEFAULT_DURATION => default_duration = uint(p).min(u32::MAX as u64) as u32,
                VIDEO => {
                    for (v, q, _) in children(p) {
                        match v {
                            PIXEL_WIDTH => width = uint(q) as u32,
                            PIXEL_HEIGHT => height = uint(q) as u32,
                            _ => {}
                        }
                    }
                }
                AUDIO => {
                    for (a, q, _) in children(p) {
                        match a {
                            SAMPLING_FREQUENCY => rate = float(q),
                            CHANNELS => channels = uint(q) as u32,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        // TrackType: 1 video, 2 audio.
        if (kind == 1) != video {
            continue;
        }
        let codec = match codec_id.as_str() {
            "V_VP9" => Some(Codec::Vp9 { width, height }),
            "V_AV1" => Some(Codec::Av1 { config: private.to_vec(), width, height }),
            "A_OPUS" => Some(Codec::Opus { head: private.to_vec(), channels, rate: if rate > 0.0 { rate as u32 } else { 48000 } }),
            _ => None,
        };
        let init = Init { track_id: number, timescale: 1_000_000_000, default_duration, codec };
        if init.codec.is_some() {
            return init;
        }
        first.get_or_insert(init);
    }
    first.unwrap_or(Init { track_id: 0, timescale: 0, default_duration: 0, codec: None })
}

/// End (offset in `b`) of a Cluster of unknown size starting at its payload `start`: the first
/// element that cannot belong to it. None while its end has not been appended yet.
pub fn unknown_cluster_end(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    loop {
        let (eid, il) = id(b.get(i..)?)?;
        if !CLUSTER_CHILDREN.contains(&eid) {
            return Some(i);
        }
        let (sz, sl) = size(b.get(i + il..)?)?;
        if sz == UNKNOWN {
            return Some(i); // a malformed child: end the cluster here
        }
        let end = i + il + sl + sz as usize;
        if end > b.len() {
            return None;
        }
        i = end;
    }
}

/// The frames of one Cluster payload for `init`'s track. Offsets are relative to `cluster`
/// (the payload); times in seconds. `alpha`: the alpha frames (block additions) instead, with
/// the same times and keyframes.
pub fn parse_cluster(cluster: &[u8], init: &Init, scale: u64, alpha: bool) -> Vec<Sample> {
    let tick = scale as f64 / 1e9;
    let mut base = 0u64;
    // (relative timecode, key, explicit duration in ticks, offset, length) per frame.
    let mut raw: Vec<(i64, bool, Option<u64>, usize, usize)> = Vec::new();
    let payload_offset = |whole: &[u8], part: &[u8]| part.as_ptr() as usize - whole.as_ptr() as usize;
    for (eid, p, _) in children(cluster) {
        match eid {
            CLUSTER_TIMECODE => base = uint(p),
            SIMPLE_BLOCK if !alpha => {
                if let Some((track, tc, flags, off)) = block_header(p) {
                    if track == init.track_id && flags & 0x06 == 0 {
                        let at = payload_offset(cluster, p) + off;
                        raw.push((tc, flags & 0x80 != 0, None, at, p.len() - off));
                    }
                }
            }
            BLOCK_GROUP => {
                let mut block = None;
                let mut dur = None;
                let mut key = true;
                for (g, q, _) in children(p) {
                    match g {
                        BLOCK => block = Some(q),
                        BLOCK_DURATION => dur = Some(uint(q)),
                        REFERENCE_BLOCK => key = false,
                        _ => {}
                    }
                }
                if let Some(q) = block {
                    if let Some((track, tc, flags, off)) = block_header(q) {
                        if track == init.track_id && flags & 0x06 == 0 {
                            if !alpha {
                                raw.push((tc, key, dur, payload_offset(cluster, q) + off, q.len() - off));
                            } else if let Some(a) = additional(p) {
                                raw.push((tc, key, dur, payload_offset(cluster, a), a.len()));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let default = init.default_duration as f64 / 1e9;
    let mut out: Vec<Sample> = raw
        .iter()
        .map(|&(tc, key, dur, off, len)| {
            let pts = (base as i64 + tc) as f64 * tick;
            Sample { pts, dts: pts, dur: dur.map_or(default, |d| d as f64 * tick), key, off, len }
        })
        .collect();
    // Frames without a duration last until the next one (the last one as long as the one before).
    let mut last = default;
    for i in 0..out.len() {
        if out[i].dur <= 0.0 {
            out[i].dur = match out.get(i + 1) {
                Some(n) if n.pts > out[i].pts => n.pts - out[i].pts,
                _ => last,
            };
        }
        last = out[i].dur;
    }
    out
}

/// A Block header: track number, timecode relative to the cluster, flags, header length.
fn block_header(b: &[u8]) -> Option<(u32, i64, u8, usize)> {
    let (track, n) = size(b)?;
    let tc = i16::from_be_bytes([*b.get(n)?, *b.get(n + 1)?]) as i64;
    let flags = *b.get(n + 2)?;
    Some((track as u32, tc, flags, n + 3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vints() {
        assert_eq!(id(&[0x1A, 0x45, 0xDF, 0xA3]), Some((EBML, 4)));
        assert_eq!(id(&[0xA3]), Some((SIMPLE_BLOCK, 1)));
        assert_eq!(size(&[0x81]), Some((1, 1)));
        assert_eq!(size(&[0x40, 0x02]), Some((2, 2)));
        assert_eq!(size(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), Some((UNKNOWN, 8)));
        assert_eq!(size(&[0xFF]), Some((UNKNOWN, 1)));
    }

    #[test]
    fn clip_webm() {
        let b = std::fs::read(crate::tests_dir().join("media").join("clip.webm")).unwrap();
        let (eid, _, _) = children(&b).nth(1).unwrap();
        assert_eq!(eid, SEGMENT);
        let seg = children(&b).nth(1).unwrap().1;
        let scale = children(seg).find(|c| c.0 == INFO).map_or(1_000_000, |c| timecode_scale(c.1));
        let tracks = children(seg).find(|c| c.0 == TRACKS).unwrap().1;
        let v = parse_tracks(tracks, true);
        assert!(matches!(v.codec, Some(Codec::Vp9 { width: 320, .. })), "{v:?}");
        let a = parse_tracks(tracks, false);
        assert!(matches!(a.codec, Some(Codec::Opus { channels: 1 | 2, .. })), "{a:?}");
        let mut frames = 0;
        let mut keys = 0;
        let mut end = 0.0f64;
        for (_, c, _) in children(seg).filter(|c| c.0 == CLUSTER) {
            for s in parse_cluster(c, &v, scale, false) {
                assert!(s.off + s.len <= c.len() && s.dur > 0.0);
                frames += 1;
                keys += s.key as usize;
                end = end.max(s.pts + s.dur);
            }
        }
        assert!(frames > 10 && keys >= 1 && end > 1.0, "{frames} {keys} {end}");
    }
}
