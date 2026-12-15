//! Making WEMs without Wwise: a plain WAV (PCM of any bit depth, or float) as a Wwise PCM
//! WEM, 16-bit, laid out the way Wwise writes them (as in BioShock Infinite's banks): a
//! 0x18-byte fmt chunk (tag 0xFFFE, cbSize 6, 16 valid bits, the channel mask), a 4-byte
//! `JUNK` chunk so the samples start at 0x40, then `data`.

use super::ConvertError;
use super::wem::Wem;
use crate::format::{AudioFormat, Reject};
use crate::formats::riff::{Riff, parse_prefix};

/// A WEM made from a WAV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    /// What changed on the way, such as the bit depth.
    pub notes: Vec<String>,
}

/// Make a Wwise PCM WEM (16-bit) from a WAV. With `like` (the WEM it will replace, or the
/// start of one), the WAV must have its channel count and sample rate, and the WEM gets its
/// byte order.
pub fn wav_to_wem(wav: &[u8], like: Option<&[u8]>) -> Result<Encoded, ConvertError> {
    let info = Riff.parse(wav).map_err(|e| match e {
        Reject::Bad(reason) => ConvertError::Invalid(format!("the WAV doesn't read: {reason}")),
        Reject::NoMatch => ConvertError::Invalid("not a WAV file".into()),
    })?;
    if info.wwise {
        return Err(ConvertError::Invalid("it's already a WEM".into()));
    }
    let w = Wem::parse(wav)?;
    let f = w.fmt.start;
    let extensible = w.tag == 0xFFFE && w.fmt_len() >= 40;
    let float = match (w.tag, if extensible { Some(w.u16(f + 24)?) } else { None }) {
        (1, _) | (0xFFFE, Some(1)) => false,
        (3, _) | (0xFFFE, Some(3)) => true,
        _ => return Err(ConvertError::Unsupported(format!("making a WEM from {} (only PCM and float WAVs)", info.codec))),
    };
    let channels = usize::from(w.channels);
    let width = usize::from(w.block_align) / channels.max(1);
    if channels == 0 || usize::from(w.block_align) != channels * width || !matches!((float, width), (false, 1..=4) | (true, 4 | 8)) {
        return Err(ConvertError::Invalid(format!("{} channels in {}-byte frames", w.channels, w.block_align)));
    }
    let body = &wav[w.body.clone()];
    let body = &body[..body.len() - body.len() % usize::from(w.block_align)];
    let samples = to_i16(body, width, float);

    let mut notes = Vec::new();
    if (float, width) != (false, 2) {
        notes.push(format!("made 16-bit from {}", info.codec));
    }
    let big_endian = match like {
        Some(like) => {
            let old = parse_prefix(like).map_err(|_| ConvertError::Invalid("the WEM it replaces doesn't read".into()))?;
            if (old.channels, old.sample_rate) != (w.channels, w.sample_rate) {
                return Err(ConvertError::Invalid(format!(
                    "the WAV is {} channel(s) at {} Hz, but the WEM it replaces is {} at {} Hz; resample or remix it to match first",
                    w.channels, w.sample_rate, old.channels, old.sample_rate
                )));
            }
            old.big_endian
        }
        None => false,
    };
    let mask = match if extensible { w.u32(f + 20)? } else { 0 } {
        0 => default_mask(w.channels),
        m => m,
    };
    let bytes = pcm_wem(&samples, w.channels, w.sample_rate, mask, big_endian);
    Ok(Encoded { bytes, notes })
}

/// Interleaved samples of `width` bytes (little-endian; 8-bit unsigned) to 16-bit, rounded.
fn to_i16(body: &[u8], width: usize, float: bool) -> Vec<i16> {
    let clamp = |v: i64| v.clamp(-32768, 32767) as i16;
    let from_float = |x: f64| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    body.chunks_exact(width)
        .map(|s| match (float, width) {
            (false, 1) => (i16::from(s[0]) - 128) << 8,
            (false, 2) => i16::from_le_bytes([s[0], s[1]]),
            (false, 3) => clamp((i64::from(i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) + 0x80) >> 8),
            (false, _) => clamp((i64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]])) + 0x8000) >> 16),
            (true, 4) => from_float(f64::from(f32::from_le_bytes([s[0], s[1], s[2], s[3]]))),
            (true, _) => from_float(f64::from_le_bytes(s.try_into().unwrap())),
        })
        .collect()
}

/// The usual speaker layout for a channel count (mono is front centre, as Wwise writes it).
fn default_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        4 => 0x33,
        6 => 0x3F,
        8 => 0x63F,
        n => (1u32 << n.min(18)) - 1,
    }
}

/// A Wwise PCM WEM holding these 16-bit samples.
fn pcm_wem(samples: &[i16], channels: u16, rate: u32, mask: u32, big_endian: bool) -> Vec<u8> {
    let (u16b, u32b) = if big_endian {
        (u16::to_be_bytes as fn(u16) -> [u8; 2], u32::to_be_bytes as fn(u32) -> [u8; 4])
    } else {
        (u16::to_le_bytes as fn(u16) -> [u8; 2], u32::to_le_bytes as fn(u32) -> [u8; 4])
    };
    let data_len = samples.len() * 2;
    let align = channels * 2;
    let mut out = Vec::with_capacity(0x40 + data_len + 1);
    out.extend_from_slice(if big_endian { b"RIFX" } else { b"RIFF" });
    out.extend_from_slice(&[0; 4]); // the RIFF size, below
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&u32b(0x18));
    out.extend_from_slice(&u16b(0xFFFE));
    out.extend_from_slice(&u16b(channels));
    out.extend_from_slice(&u32b(rate));
    out.extend_from_slice(&u32b(rate * u32::from(align)));
    out.extend_from_slice(&u16b(align));
    out.extend_from_slice(&u16b(16));
    out.extend_from_slice(&u16b(6)); // cbSize
    out.extend_from_slice(&u16b(16)); // valid bits per sample
    out.extend_from_slice(&u32b(mask));
    out.extend_from_slice(b"JUNK");
    out.extend_from_slice(&u32b(4));
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&u32b(data_len as u32));
    for &s in samples {
        out.extend_from_slice(&u16b(s as u16));
    }
    if data_len % 2 == 1 {
        out.push(0);
    }
    let riff_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&u32b(riff_size));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::convert_wem;

    /// A WAV: `tag` 1 or 3, `bits` per sample, the given little-endian sample bytes.
    fn wav(tag: u16, channels: u16, bits: u16, body: &[u8]) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut w = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        for v in [tag, channels] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(&8000u32.to_le_bytes());
        w.extend_from_slice(&(8000 * u32::from(align)).to_le_bytes());
        for v in [align, bits] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(body.len() as u32).to_le_bytes());
        w.extend_from_slice(body);
        if body.len() % 2 == 1 {
            w.push(0);
        }
        let size = (w.len() - 8) as u32;
        w[4..8].copy_from_slice(&size.to_le_bytes());
        w
    }

    fn samples_of(wem: &[u8]) -> Vec<i16> {
        crate::decode::decode_file(wem).unwrap().samples
    }

    #[test]
    fn a_16_bit_wav_becomes_a_wwise_pcm_wem_with_the_same_samples() {
        let body: Vec<u8> = [0x1234i16, -2, 300, -32768].iter().flat_map(|s| s.to_le_bytes()).collect();
        let e = wav_to_wem(&wav(1, 2, 16, &body), None).unwrap();
        assert!(e.notes.is_empty());
        assert_eq!(&e.bytes[..4], b"RIFF");
        assert_eq!(&e.bytes[0x38..0x3C], b"data", "samples start at 0x40, as Wwise writes them");
        let info = Riff.parse(&e.bytes).unwrap();
        assert!(info.wwise);
        assert_eq!((info.codec.as_str(), info.channels, info.sample_rate, info.samples), ("PCM 16-bit", 2, 8000, Some(2)));
        assert_eq!(info.size, e.bytes.len() as u64);
        assert_eq!(samples_of(&e.bytes), vec![0x1234, -2, 300, -32768]);
        assert_eq!(convert_wem(&e.bytes).unwrap().extension, "wav");
    }

    #[test]
    fn other_depths_are_made_16_bit_and_rounded() {
        let cases: [(u16, u16, Vec<u8>, Vec<i16>); 5] = [
            (1, 8, vec![0x80, 0xFF, 0x00], vec![0, 127 << 8, -32768]),
            (1, 24, vec![0x80, 0x34, 0x12, 0x7F, 0x34, 0x12, 0xFF, 0xFF, 0x7F], vec![0x1235, 0x1234, 32767]),
            (1, 32, [0x1234_8000i32, -1].iter().flat_map(|v| v.to_le_bytes()).collect(), vec![0x1235, 0]),
            (3, 32, [0.5f32, -2.0].iter().flat_map(|v| v.to_le_bytes()).collect(), vec![16384, -32767]),
            (3, 64, [-0.25f64].iter().flat_map(|v| v.to_le_bytes()).collect(), vec![-8192]),
        ];
        for (tag, bits, body, expected) in cases {
            let e = wav_to_wem(&wav(tag, 1, bits, &body), None).unwrap();
            assert_eq!(e.notes.len(), 1, "{bits}-bit: {:?}", e.notes);
            assert_eq!(samples_of(&e.bytes), expected, "{tag} {bits}-bit");
        }
    }

    #[test]
    fn like_checks_the_format_and_gives_the_byte_order() {
        let mono = wav(1, 1, 16, &[1, 0, 2, 0]);
        let old_le = wav_to_wem(&mono, None).unwrap().bytes;
        let mut old_be = pcm_wem(&[5], 1, 8000, 4, true);
        assert!(Riff.parse(&old_be).unwrap().big_endian);
        assert_eq!(wav_to_wem(&mono, Some(&old_le)).unwrap().bytes, old_le);
        let be = wav_to_wem(&mono, Some(&old_be)).unwrap().bytes;
        assert_eq!(&be[..4], b"RIFX");
        assert_eq!(samples_of(&be), vec![1, 2]);
        old_be[0x1B] = 0; // the old WEM at another rate (the low byte of its big-endian rate)
        assert!(matches!(wav_to_wem(&mono, Some(&old_be)), Err(ConvertError::Invalid(r)) if r.contains("resample")));
        let stereo = wav(1, 2, 16, &[0; 8]);
        assert!(matches!(wav_to_wem(&stereo, Some(&old_le)), Err(ConvertError::Invalid(r)) if r.contains("2 channel(s)")));
    }

    #[test]
    fn what_cant_be_made_a_wem_says_why() {
        let wem = wav_to_wem(&wav(1, 1, 16, &[0; 4]), None).unwrap().bytes;
        assert!(matches!(wav_to_wem(&wem, None), Err(ConvertError::Invalid(r)) if r.contains("already a WEM")));
        let adpcm = wav(2, 1, 4, &[0; 4]);
        assert!(wav_to_wem(&adpcm, None).is_err());
        assert!(matches!(wav_to_wem(b"OggS", None), Err(ConvertError::Invalid(_))));
    }
}
