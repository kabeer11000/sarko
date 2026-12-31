//! decodeAudioData: WAV, MP3, Ogg Vorbis, FLAC and AAC/MP4 through symphonia (pure Rust), then
//! resampled to the context's rate. Runs outside the tab arena: symphonia keeps lazy tables.
//! ponytail: decodes on the page thread in one go (a few hundred ms for a long track) and
//! resamples linearly.

use std::io::Cursor;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Samples one call may produce (128 MiB of f32).
const MAX_SAMPLES: usize = 1 << 25;

/// Planar channels at `rate` Hz, or None for data that is not decodable audio.
pub fn decode(data: &[u8], rate: f64) -> Option<Vec<Vec<f32>>> {
    let stream = MediaSourceStream::new(Box::new(Cursor::new(data.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe().probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default()).ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let id = track.id;
    let Some(CodecParameters::Audio(params)) = &track.codec_params else { return None };
    let mut decoder = symphonia::default::get_codecs().make_audio_decoder(params, &AudioDecoderOptions::default()).ok()?;
    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut from = 0;
    let mut interleaved: Vec<f32> = Vec::new();
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id != id {
            continue;
        }
        // A damaged packet is skipped, as browsers do.
        let Ok(audio) = decoder.decode(&packet) else { continue };
        let count = audio.spec().channels().count();
        if count == 0 || count > 32 {
            return None;
        }
        if channels.is_empty() {
            channels = vec![Vec::new(); count];
            from = audio.spec().rate();
        }
        audio.copy_to_vec_interleaved(&mut interleaved);
        for (c, out) in channels.iter_mut().enumerate() {
            out.extend(interleaved.iter().skip(c).step_by(count));
        }
        if channels.iter().map(Vec::len).sum::<usize>() > MAX_SAMPLES {
            return None;
        }
    }
    let len = channels.first().map_or(0, Vec::len);
    if len == 0 || from == 0 {
        return None;
    }
    let step = from as f64 / rate;
    if step == 1.0 {
        return Some(channels);
    }
    let out = (len as f64 / step).ceil() as usize;
    if out.saturating_mul(channels.len()) > MAX_SAMPLES {
        return None;
    }
    Some(
        channels
            .iter()
            .map(|c| {
                (0..out)
                    .map(|i| {
                        let at = i as f64 * step;
                        let k = (at as usize).min(len - 1);
                        let a = c[k];
                        a + (c[(k + 1).min(len - 1)] - a) * (at - k as f64) as f32
                    })
                    .collect()
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_and_resamples_a_wav() {
        // 16-bit mono PCM, 4 frames at 8 kHz.
        let samples: [i16; 4] = [0, 16384, -16384, 0];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&44u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
            wav.extend_from_slice(&v.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8u32.to_le_bytes());
        wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let out = super::decode(&wav, 16000.0).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][..4], [0.0, 0.25, 0.5, 0.0]);
        assert!(super::decode(b"not audio", 8000.0).is_none());
    }
}
