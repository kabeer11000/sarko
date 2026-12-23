//! Fragmented MP4 (ISO BMFF, ISO/IEC 14496-12) parsing for Media Source Extensions: the codec
//! configuration of an init segment and the sample index of each `moof`. Pure parsing, no I/O:
//! mse.rs feeds it the appended bytes, mft.rs decodes the samples it finds.
//!
//! This is how Chromium and Firefox implement MSE: they parse fMP4 themselves and hand coded
//! samples to decoders. Media Foundation's MP4 *source* assumes a complete file (read-ahead in
//! 256 KB blocks, short reads taken as consumed) and deadlocks on a stream the page grows as
//! it plays (YouTube).

/// Codec configuration of the (single) track of an init segment.
#[derive(Clone, Debug, PartialEq)]
pub enum Codec {
    /// H.264: parameter sets and the NAL length-prefix size (avcC).
    Avc { sps: Vec<Vec<u8>>, pps: Vec<Vec<u8>>, nal_len: usize, width: u32, height: u32 },
    /// AAC: AudioSpecificConfig (esds DecoderSpecificInfo), channels and rate (mp4a entry).
    Aac { asc: Vec<u8>, channels: u32, rate: u32 },
    /// VP9 (vp09 entry, WebM V_VP9): frames carry their own headers.
    Vp9 { width: u32, height: u32 },
    /// AV1 (av01 entry / WebM V_AV1): the AV1CodecConfigurationRecord (av1C).
    Av1 { config: Vec<u8>, width: u32, height: u32 },
    /// Opus: the identification header (OpusHead, RFC 7845 5.1; WebM CodecPrivate, or built
    /// from an MP4 dOps box), channels, input rate.
    Opus { head: Vec<u8>, channels: u32, rate: u32 },
}

impl Codec {
    pub fn video(&self) -> bool {
        matches!(self, Codec::Avc { .. } | Codec::Vp9 { .. } | Codec::Av1 { .. })
    }
    /// Coded picture size (video).
    pub fn size(&self) -> (u32, u32) {
        match self {
            Codec::Avc { width, height, .. } | Codec::Vp9 { width, height } | Codec::Av1 { width, height, .. } => (*width, *height),
            _ => (0, 0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Init {
    /// tkhd track_ID of the track this SourceBuffer plays (fragments of other tracks are skipped).
    pub track_id: u32,
    pub timescale: u32,
    pub default_duration: u32,
    pub codec: Option<Codec>,
}

/// One coded sample: times in seconds, its bytes at `off..off + len` of the appended stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub pts: f64,
    pub dts: f64,
    pub dur: f64,
    pub key: bool,
    pub off: usize,
    pub len: usize,
}

pub fn be16(b: &[u8], i: usize) -> u16 {
    b.get(i..i + 2).map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
}
pub fn be32(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |s| u32::from_be_bytes(s.try_into().unwrap()))
}
pub fn be64(b: &[u8], i: usize) -> u64 {
    b.get(i..i + 8).map_or(0, |s| u64::from_be_bytes(s.try_into().unwrap()))
}

/// Child boxes of `b`: (type, payload, offset of the box within `b`).
pub fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8], usize)> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let size = be32(b, i) as usize;
        if size < 8 || i + size > b.len() {
            return None;
        }
        let item = (&b[i + 4..i + 8], &b[i + 8..i + size], i);
        i += size;
        Some(item)
    })
}

pub fn find<'a>(b: &'a [u8], path: &[&[u8]]) -> Option<&'a [u8]> {
    let (first, rest) = path.split_first()?;
    let (_, payload, _) = boxes(b).find(|(t, _, _)| t == first)?;
    if rest.is_empty() { Some(payload) } else { find(payload, rest) }
}

/// The init segment's first decodable track: its id (tkhd), timescale (mdhd), default sample
/// duration (its trex), codec (stsd). A muxed init (audio + video) plays its first such track.
/// `video`: the kind of track the SourceBuffer plays (a muxed init appended to a video and an
/// audio SourceBuffer gives each its own track); None takes the first decodable one.
pub fn parse_init(moov: &[u8], video: Option<bool>) -> Init {
    let traks: Vec<&[u8]> = boxes(moov).filter(|(t, _, _)| *t == b"trak").map(|(_, p, _)| p).collect();
    let mut first = None;
    for trak in traks {
        let init = parse_trak(moov, trak);
        if init.codec.as_ref().is_some_and(|c| video.is_none_or(|v| c.video() == v)) {
            return init;
        }
        first.get_or_insert(init);
    }
    first.unwrap_or(Init { track_id: 0, timescale: 0, default_duration: 0, codec: None })
}

fn parse_trak(moov: &[u8], trak: &[u8]) -> Init {
    let track_id = find(trak, &[b"tkhd"]).map_or(0, |t| if t[0] == 1 { be32(t, 20) } else { be32(t, 12) });
    let mdhd = find(trak, &[b"mdia", b"mdhd"]);
    let timescale = mdhd.map_or(0, |m| if m[0] == 1 { be32(m, 20) } else { be32(m, 12) });
    let default_duration = find(moov, &[b"mvex"])
        .and_then(|mvex| boxes(mvex).filter(|(t, _, _)| *t == b"trex").map(|(_, p, _)| p).find(|t| track_id == 0 || be32(t, 4) == track_id))
        .map_or(0, |t| be32(t, 12));
    let codec = find(trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).and_then(|stsd| {
        // stsd: version/flags (4), entry count (4), then sample entries.
        let (kind, entry, _) = boxes(stsd.get(8..)?).next()?;
        match kind {
            b"avc1" | b"avc3" => {
                // VisualSampleEntry: 78 bytes before its child boxes; width/height at 24/26.
                let (width, height) = (be16(entry, 24) as u32, be16(entry, 26) as u32);
                let avcc = find(entry.get(78..)?, &[b"avcC"])?;
                parse_avcc(avcc, width, height)
            }
            b"vp09" => Some(Codec::Vp9 { width: be16(entry, 24) as u32, height: be16(entry, 26) as u32 }),
            b"av01" => {
                let (width, height) = (be16(entry, 24) as u32, be16(entry, 26) as u32);
                let config = find(entry.get(78..)?, &[b"av1C"]).map_or(Vec::new(), <[u8]>::to_vec);
                Some(Codec::Av1 { config, width, height })
            }
            b"Opus" => {
                let channels = be16(entry, 16) as u32;
                let dops = find(entry.get(28..)?, &[b"dOps"])?;
                Some(Codec::Opus { head: opus_head(dops)?, channels, rate: 48000 })
            }
            b"mp4a" => {
                // AudioSampleEntry: channel count at 16, sample rate (16.16) at 24; 28 bytes.
                let channels = be16(entry, 16) as u32;
                let rate = be32(entry, 24) >> 16;
                let esds = find(entry.get(28..)?, &[b"esds"])?;
                let asc = decoder_specific_info(esds.get(4..)?)?;
                Some(Codec::Aac { asc, channels, rate })
            }
            _ => None,
        }
    });
    Init { track_id, timescale, default_duration, codec }
}

/// An OpusHead (RFC 7845 5.1, little-endian) from an MP4 dOps box (Opus in ISOBMFF 4.3.2,
/// big-endian, no magic): version, channels, pre-skip, input rate, gain, mapping family (+ table).
fn opus_head(d: &[u8]) -> Option<Vec<u8>> {
    let channels = *d.get(1)?;
    let mut h = b"OpusHead".to_vec();
    h.push(1);
    h.push(channels);
    h.extend_from_slice(&be16(d, 2).to_le_bytes());
    h.extend_from_slice(&be32(d, 4).to_le_bytes());
    h.extend_from_slice(&be16(d, 8).to_le_bytes());
    let family = *d.get(10)?;
    h.push(family);
    if family != 0 {
        h.extend_from_slice(d.get(11..13 + channels as usize)?);
    }
    Some(h)
}

/// avcC (ISO/IEC 14496-15 5.3.3.1): length size and the SPS/PPS parameter sets.
fn parse_avcc(b: &[u8], width: u32, height: u32) -> Option<Codec> {
    let nal_len = (*b.get(4)? & 3) as usize + 1;
    let mut i = 5;
    let sets = |count: usize, i: &mut usize| -> Option<Vec<Vec<u8>>> {
        let mut v = Vec::new();
        for _ in 0..count {
            let n = be16(b, *i) as usize;
            v.push(b.get(*i + 2..*i + 2 + n)?.to_vec());
            *i += 2 + n;
        }
        Some(v)
    };
    let n_sps = (*b.get(i)? & 0x1f) as usize;
    i += 1;
    let sps = sets(n_sps, &mut i)?;
    let n_pps = *b.get(i)? as usize;
    i += 1;
    let pps = sets(n_pps, &mut i)?;
    Some(Codec::Avc { sps, pps, nal_len, width, height })
}

/// The DecoderSpecificInfo (tag 5) inside an esds ES_Descriptor (ISO/IEC 14496-1 7.2.6).
fn decoder_specific_info(b: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    while i < b.len() {
        let tag = b[i];
        i += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let c = *b.get(i)?;
            i += 1;
            len = (len << 7) | (c & 0x7f) as usize;
            if c & 0x80 == 0 {
                break;
            }
        }
        match tag {
            // ES_Descriptor: ES_ID (2), flags (1), optional fields, then nested descriptors.
            3 => {
                let flags = *b.get(i + 2)?;
                i += 3;
                if flags & 0x80 != 0 {
                    i += 2;
                }
                if flags & 0x40 != 0 {
                    i += 1 + *b.get(i)? as usize;
                }
                if flags & 0x20 != 0 {
                    i += 2;
                }
            }
            // DecoderConfigDescriptor: 13 fixed bytes, then nested descriptors.
            4 => i += 13,
            5 => return b.get(i..i + len).map(<[u8]>::to_vec),
            _ => i += len,
        }
    }
    None
}

/// The samples of one `moof` (at `moof_off` of the stream, payload `moof`), whose data lies
/// in the following `mdat`. Offsets are absolute in the appended stream.
pub fn parse_fragment(moof: &[u8], moof_off: usize, init: &Init) -> Vec<Sample> {
    let ts = init.timescale.max(1) as f64;
    let mut out = Vec::new();
    for (_, traf, _) in boxes(moof).filter(|(t, _, _)| *t == b"traf") {
        let Some(tfhd) = find(traf, &[b"tfhd"]) else { continue };
        if init.track_id != 0 && be32(tfhd, 4) != init.track_id {
            continue; // another track of a muxed segment
        }
        let flags = be32(tfhd, 0) & 0xff_ffff;
        let mut o = 8; // version/flags + track id
        // default-base-is-moof (0x020000) or no base: offsets are relative to the moof start.
        let mut base = moof_off;
        if flags & 0x1 != 0 {
            base = be64(tfhd, o) as usize;
            o += 8;
        }
        if flags & 0x2 != 0 {
            o += 4; // sample description index
        }
        let mut def_dur = init.default_duration;
        let mut def_size = 0u32;
        let mut def_flags = 0u32;
        if flags & 0x8 != 0 {
            def_dur = be32(tfhd, o);
            o += 4;
        }
        if flags & 0x10 != 0 {
            def_size = be32(tfhd, o);
            o += 4;
        }
        if flags & 0x20 != 0 {
            def_flags = be32(tfhd, o);
        }
        let mut dts = find(traf, &[b"tfdt"]).map_or(0, |t| if t[0] == 1 { be64(t, 4) } else { be32(t, 4) as u64 });
        let mut data = base;
        for (_, trun, _) in boxes(traf).filter(|(t, _, _)| *t == b"trun") {
            let version = trun[0];
            let tf = be32(trun, 0) & 0xff_ffff;
            let count = be32(trun, 4) as usize;
            let mut o = 8;
            if tf & 0x1 != 0 {
                data = (base as i64 + be32(trun, o) as i32 as i64) as usize;
                o += 4;
            }
            let mut first_flags = None;
            if tf & 0x4 != 0 {
                first_flags = Some(be32(trun, o));
                o += 4;
            }
            for k in 0..count {
                let mut field = |bit: u32, default: u32| {
                    if tf & bit != 0 {
                        let v = be32(trun, o);
                        o += 4;
                        v
                    } else {
                        default
                    }
                };
                let dur = field(0x100, def_dur);
                let size = field(0x200, def_size);
                let sflags = field(0x400, if k == 0 { first_flags.unwrap_or(def_flags) } else { def_flags });
                let sflags = if k == 0 { first_flags.unwrap_or(sflags) } else { sflags };
                let cto = field(0x800, 0);
                let cto = if version == 0 { cto as i64 } else { cto as i32 as i64 };
                // sample_is_non_sync_sample: bit 16 of the sample flags.
                let key = sflags & 0x1_0000 == 0;
                out.push(Sample {
                    pts: (dts as i64 + cto) as f64 / ts,
                    dts: dts as f64 / ts,
                    dur: dur as f64 / ts,
                    key,
                    off: data,
                    len: size as usize,
                });
                dts += dur as u64;
                data += size as usize;
            }
        }
    }
    out
}

/// An H.264 sample (length-prefixed NAL units) as Annex B (start codes), with the parameter
/// sets in front of keyframes so the decoder can start (or restart after a seek) there.
pub fn avc_annexb(sample: &[u8], key: bool, sps: &[Vec<u8>], pps: &[Vec<u8>], nal_len: usize) -> Vec<u8> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut out = Vec::with_capacity(sample.len() + 64);
    if key {
        for ps in sps.iter().chain(pps) {
            out.extend_from_slice(&START);
            out.extend_from_slice(ps);
        }
    }
    let mut i = 0;
    while i + nal_len <= sample.len() {
        let n = sample[i..i + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        i += nal_len;
        let Some(nal) = sample.get(i..i + n) else { break };
        out.extend_from_slice(&START);
        out.extend_from_slice(nal);
        i += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn fragment_samples() {
        let init = Init { track_id: 1, timescale: 1000, default_duration: 0, codec: None };
        // tfhd: flags default-base-is-moof, track 1.
        let tfhd = bx(b"tfhd", &[0, 2, 0, 0, 0, 0, 0, 1]);
        let tfdt = bx(b"tfdt", &[0, 0, 0, 0, 0, 0, 0x03, 0xe8]); // 1000 = 1 s
        // trun: data offset + first sample flags + per-sample duration and size; 2 samples.
        let mut trun = vec![0, 0, 0x03, 0x05, 0, 0, 0, 2, 0, 0, 0, 100, 0, 0, 0, 0];
        trun.extend_from_slice(&[0, 0, 0, 40, 0, 0, 0, 10]);
        trun.extend_from_slice(&[0, 0, 0, 40, 0, 0, 0, 20]);
        let mut traf_payload = tfhd.clone();
        traf_payload.extend(tfdt);
        traf_payload.extend(bx(b"trun", &trun));
        let moof = bx(b"traf", &traf_payload);
        let s = parse_fragment(&moof, 500, &init);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].pts, s[0].dur, s[0].key, s[0].off, s[0].len), (1.0, 0.04, true, 600, 10));
        assert_eq!((s[1].pts, s[1].off, s[1].len), (1.04, 610, 20));
    }

    #[test]
    fn annexb_with_parameter_sets() {
        let sample = [0, 0, 0, 2, 0x65, 0xaa, 0, 0, 0, 1, 0x06];
        let out = avc_annexb(&sample, true, &[vec![0x67, 1]], &[vec![0x68, 2]], 4);
        assert_eq!(out, [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 0xaa, 0, 0, 0, 1, 0x06]);
    }

    #[test]
    fn esds_asc() {
        // ES_Descriptor(3) > DecoderConfigDescriptor(4) > DecoderSpecificInfo(5) = 12 10.
        let esds = [3, 25, 0, 1, 0, 4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2, 0x12, 0x10, 6, 1, 2];
        assert_eq!(decoder_specific_info(&esds), Some(vec![0x12, 0x10]));
    }
}
