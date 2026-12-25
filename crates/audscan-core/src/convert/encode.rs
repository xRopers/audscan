//! Making WEMs without Wwise, from files any tool writes:
//! - a plain WAV (PCM of any bit depth, or float) as a Wwise PCM WEM, 16-bit, laid out the
//!   way Wwise writes them (as in BioShock Infinite's banks): a 0x18-byte fmt chunk (tag
//!   0xFFFE, cbSize 6, 16 valid bits, the channel layout), a 4-byte `JUNK` chunk so the
//!   samples start at 0x40, then `data`;
//! - an Ogg Opus stream (mono or stereo) as a Wwise Opus WEM (tag 0x3041, Wwise 2019.2.3
//!   and later), the packets copied as they are: a 0x24-byte fmt chunk (rate 48000, average
//!   bytes, block align and bits 0, cbSize 0x12; +0x12 samples per frame, +0x14 channel
//!   layout, +0x18 samples, +0x1C packet count, +0x20 pre-skip, +0x22 version 1, +0x23
//!   mapping 0), a `seek` chunk of u16 packet sizes, then the packets in `data`. fmt, seek
//!   and data come out exactly as in Aniimo's WEMs. Wwise's `hash` and `akd ` chunks (a
//!   hash and loudness figures) aren't written (61 of 2,710 real ones have no `akd ` either).
//!
//! The channel layout at fmt+0x14 is copied from the WEM being replaced when there is one,
//! since its form depends on the Wwise version: older ones store a WAVEFORMATEXTENSIBLE
//! channel mask, newer ones (about 2018 on) channels | type << 8 | mask << 12. Without one,
//! the newer form is written.

use super::ConvertError;
use super::opus::{frame_samples, packet_samples};
use super::wem::Wem;
use crate::format::{AudioFormat, Reject};
use crate::formats::ogg;
use crate::formats::riff::{Riff, parse_prefix};

/// A WEM made from a WAV or an Ogg Opus file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    /// What changed on the way, such as the bit depth.
    pub notes: Vec<String>,
}

/// What a new WEM has to match of the one it replaces.
struct Like {
    channels: u16,
    sample_rate: u32,
    big_endian: bool,
    /// fmt+0x14, when its fmt chunk has one.
    layout: Option<u32>,
}

impl Like {
    /// Read from the WEM being replaced, or the start of one (prefetch media).
    fn read(like: &[u8]) -> Result<Self, ConvertError> {
        let old = parse_prefix(like).map_err(|_| ConvertError::Invalid("the WEM it replaces doesn't read".into()))?;
        let u32_at = |p: usize| {
            let b: [u8; 4] = like[p..p + 4].try_into().unwrap();
            if old.big_endian { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
        };
        let (mut pos, mut layout) = (12, None);
        while pos + 8 <= like.len() {
            let size = u32_at(pos + 4) as usize;
            if &like[pos..pos + 4] == b"fmt " {
                layout = (size >= 0x18 && pos + 8 + 0x18 <= like.len()).then(|| u32_at(pos + 8 + 0x14));
                break;
            }
            pos = pos.saturating_add(8 + size + size % 2);
        }
        Ok(Self { channels: old.channels, sample_rate: old.sample_rate, big_endian: old.big_endian, layout })
    }
}

/// Make a Wwise PCM WEM (16-bit) from a WAV. With `like` (the WEM it will replace, or the
/// start of one), the WAV must have its channel count and sample rate, and the WEM gets its
/// byte order and channel layout.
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
    let like = like.map(Like::read).transpose()?;
    if let Some(old) = &like
        && (old.channels, old.sample_rate) != (w.channels, w.sample_rate)
    {
        return Err(ConvertError::Invalid(format!(
            "the WAV is {} channel(s) at {} Hz, but the WEM it replaces is {} at {} Hz; resample or remix it to match first",
            w.channels, w.sample_rate, old.channels, old.sample_rate
        )));
    }
    let mask = match if extensible { w.u32(f + 20)? } else { 0 } {
        0 => default_mask(w.channels),
        m => m,
    };
    let layout = like.as_ref().and_then(|l| l.layout).unwrap_or_else(|| packed_layout(w.channels, mask));
    let big_endian = like.as_ref().is_some_and(|l| l.big_endian);
    let bytes = pcm_wem(&samples, w.channels, w.sample_rate, layout, big_endian);
    Ok(Encoded { bytes, notes })
}

/// Make a Wwise Opus WEM (tag 0x3041) from an Ogg Opus file of one mono or stereo stream,
/// without re-encoding. With `like` (the WEM it will replace), the stream must have its
/// channel count (not its rate: Wwise Opus always plays at 48 kHz), and the WEM gets its
/// channel layout.
pub fn ogg_opus_to_wem(data: &[u8], like: Option<&[u8]>) -> Result<Encoded, ConvertError> {
    let invalid = |reason: String| ConvertError::Invalid(reason);
    let (packets, granule) = ogg::packets(data).map_err(|e| invalid(format!("the Ogg file doesn't read: {e}")))?;
    let head = &packets[0];
    if head.starts_with(b"\x01vorbis") {
        return Err(ConvertError::Unsupported(
            "making a WEM from Ogg Vorbis (Wwise's Vorbis needs its own codebooks, so it would mean re-encoding): use Opus or a WAV".into(),
        ));
    }
    if !head.starts_with(b"OpusHead") || head.len() < 19 {
        return Err(invalid("not an Ogg Opus file".into()));
    }
    if head[8] >= 16 {
        return Err(ConvertError::Unsupported(format!("Ogg Opus version {}", head[8])));
    }
    let (channels, preskip, gain, family) =
        (u16::from(head[9]), u16::from_le_bytes([head[10], head[11]]), i16::from_le_bytes([head[16], head[17]]), head[18]);
    if family != 0 || !(1..=2).contains(&channels) {
        return Err(ConvertError::Unsupported(format!(
            "Ogg Opus with {channels} channels (channel mapping family {family}); only mono and stereo"
        )));
    }
    if !packets.get(1).is_some_and(|p| p.starts_with(b"OpusTags")) {
        return Err(invalid("no OpusTags packet after OpusHead".into()));
    }
    let audio = &packets[2..];
    if audio.is_empty() {
        return Err(invalid("the stream has no audio packets".into()));
    }
    let mut total = 0;
    for p in audio {
        if p.len() > usize::from(u16::MAX) {
            return Err(invalid(format!("a {}-byte packet: Wwise lists packet sizes in 16 bits", p.len())));
        }
        total += packet_samples(p)?;
    }
    let end = granule.filter(|&g| g > 0).ok_or_else(|| invalid("no granule position gives the stream's length".into()))? as u64;
    let samples = end.checked_sub(u64::from(preskip)).filter(|&s| s > 0 && end <= total);
    let samples = samples.ok_or_else(|| invalid(format!("the last granule position ({end}) doesn't fit the packets ({total} samples)")))?;

    let mut notes = Vec::new();
    if gain != 0 {
        notes.push(format!("the stream's output gain ({:+.1} dB) is dropped: Wwise Opus has no field for it", f64::from(gain) / 256.0));
    }
    let like = like.map(Like::read).transpose()?;
    if let Some(old) = &like {
        if old.channels != channels {
            return Err(invalid(format!(
                "the Opus stream has {channels} channel(s), but the WEM it replaces has {}; remix it to match first",
                old.channels
            )));
        }
        if old.big_endian {
            return Err(ConvertError::Unsupported("a big-endian (RIFX) Opus WEM".into()));
        }
    }
    let layout = like.as_ref().and_then(|l| l.layout).unwrap_or_else(|| packed_layout(channels, default_mask(channels)));

    let data_len: usize = audio.iter().map(Vec::len).sum();
    let mut fmt = Vec::with_capacity(0x24);
    fmt.extend_from_slice(&0x3041u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&48000u32.to_le_bytes());
    // Average bytes a second, worked out in single precision as Wwise does (all 2,710 of
    // Aniimo's Opus WEMs checked match).
    fmt.extend_from_slice(&((data_len as f32 * 48000.0 / samples as f32) as u32).to_le_bytes());
    fmt.extend_from_slice(&[0; 4]); // block align, bits per sample
    fmt.extend_from_slice(&0x12u16.to_le_bytes()); // cbSize
    fmt.extend_from_slice(&(frame_samples(audio[0][0]) as u16).to_le_bytes());
    fmt.extend_from_slice(&layout.to_le_bytes());
    fmt.extend_from_slice(&(samples.min(u64::from(u32::MAX)) as u32).to_le_bytes());
    fmt.extend_from_slice(&(audio.len() as u32).to_le_bytes());
    fmt.extend_from_slice(&preskip.to_le_bytes());
    fmt.extend_from_slice(&[1, 0]); // codec version, channel mapping
    let seek: Vec<u8> = audio.iter().flat_map(|p| (p.len() as u16).to_le_bytes()).collect();
    let bytes = riff(&[(b"fmt ", fmt), (b"seek", seek), (b"data", audio.concat())], false);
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

/// The usual speaker mask for a channel count (mono is front centre, as Wwise writes it).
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

/// Newer Wwise's channel layout field: channel count, type 1 (standard), speaker mask.
fn packed_layout(channels: u16, mask: u32) -> u32 {
    u32::from(channels & 0xFF) | 1 << 8 | mask << 12
}

/// A Wwise PCM WEM holding these 16-bit samples.
fn pcm_wem(samples: &[i16], channels: u16, rate: u32, layout: u32, big_endian: bool) -> Vec<u8> {
    let u16b = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let u32b = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let align = channels * 2;
    let mut fmt = Vec::with_capacity(0x18);
    for v in [0xFFFE, channels] {
        fmt.extend_from_slice(&u16b(v));
    }
    fmt.extend_from_slice(&u32b(rate));
    fmt.extend_from_slice(&u32b(rate * u32::from(align)));
    for v in [align, 16, 6, 16] {
        fmt.extend_from_slice(&u16b(v)); // block align, bits, cbSize, valid bits
    }
    fmt.extend_from_slice(&u32b(layout));
    let data = samples.iter().flat_map(|&s| u16b(s as u16)).collect();
    riff(&[(b"fmt ", fmt), (b"JUNK", vec![0; 4]), (b"data", data)], big_endian)
}

/// A RIFF (or RIFX) WAVE file of these chunks, each padded to an even length.
fn riff(chunks: &[(&[u8; 4], Vec<u8>)], big_endian: bool) -> Vec<u8> {
    let u32b = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let mut out = Vec::with_capacity(12 + chunks.iter().map(|(_, c)| 9 + c.len()).sum::<usize>());
    out.extend_from_slice(if big_endian { b"RIFX" } else { b"RIFF" });
    out.extend_from_slice(&[0; 4]); // the RIFF size, below
    out.extend_from_slice(b"WAVE");
    for (id, body) in chunks {
        out.extend_from_slice(*id);
        out.extend_from_slice(&u32b(body.len() as u32));
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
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

    /// An Ogg Opus file: OpusHead (with this gain and mapping family), OpusTags, then the
    /// packets, the last page's granule position `end`.
    fn opus_ogg(channels: u8, preskip: u16, gain: i16, family: u8, packets: &[Vec<u8>], end: i64) -> Vec<u8> {
        use crate::convert::ogg_out::OggWriter;
        let mut ogg = OggWriter::new(7);
        let mut head = b"OpusHead\x01".to_vec();
        head.push(channels);
        head.extend_from_slice(&preskip.to_le_bytes());
        head.extend_from_slice(&44100u32.to_le_bytes());
        head.extend_from_slice(&gain.to_le_bytes());
        head.push(family);
        ogg.packet(&head, 0);
        ogg.flush();
        ogg.packet(b"OpusTags\x04\0\0\0test\0\0\0\0", 0);
        ogg.flush();
        for (i, p) in packets.iter().enumerate() {
            ogg.packet(p, if i + 1 == packets.len() { end } else { 960 * (i as i64 + 1) });
        }
        ogg.finish()
    }

    /// 20 ms CELT packets (TOC 0xF8), some over 255 bytes.
    fn celt_packets(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| [vec![0xF8], vec![i as u8; if i % 3 == 1 { 400 } else { 20 + i }]].concat()).collect()
    }

    #[test]
    fn ogg_opus_becomes_a_wwise_opus_wem_with_the_same_packets() {
        let packets = celt_packets(6);
        let ogg = opus_ogg(2, 312, 0, 0, &packets, 960 * 6 - 100);
        let e = ogg_opus_to_wem(&ogg, None).unwrap();
        assert!(e.notes.is_empty(), "{:?}", e.notes);
        let w = Wem::parse(&e.bytes).unwrap();
        let f = w.fmt.start;
        assert_eq!((w.tag, w.channels, w.sample_rate, w.block_align, w.bits, w.fmt_len()), (0x3041, 2, 48000, 0, 0, 0x24));
        let fields = (w.u16(f + 0x12).unwrap(), w.u32(f + 0x14).unwrap(), w.u32(f + 0x18).unwrap(), w.u32(f + 0x1C).unwrap(), w.u16(f + 0x20).unwrap());
        assert_eq!(fields, (960, 0x3102, 960 * 6 - 100 - 312, 6, 312));
        assert_eq!(&e.bytes[f + 0x10..f + 0x12], &[0x12, 0], "cbSize as Wwise writes it");
        assert_eq!(&e.bytes[f + 0x22..f + 0x24], &[1, 0], "codec version 1 (vgmstream requires it), mapping 0");
        let info = Riff.parse(&e.bytes).unwrap();
        assert!(info.wwise && info.size == e.bytes.len() as u64);
        assert_eq!((info.codec.as_str(), info.samples), ("Wwise Opus (WEM)", Some(960 * 6 - 100 - 312)));

        // Back to Ogg: the same packets and length.
        let back = convert_wem(&e.bytes).unwrap();
        let (again, granule) = ogg::packets(&back.bytes).unwrap();
        assert_eq!(&again[2..], packets.as_slice());
        assert_eq!(granule, Some(960 * 6 - 100));
        assert_eq!(ogg_opus_to_wem(&back.bytes, None).unwrap().bytes, e.bytes, "WEM -> Ogg -> WEM is exact");
    }

    #[test]
    fn opus_like_checks_channels_and_keeps_the_layout() {
        let mut rng = audscan_fixtures::Rng::new(4);
        let old = audscan_fixtures::wwise_opus_wem(1, 4, 3000, 312, &mut rng);
        let mono = opus_ogg(1, 312, 0, 0, &celt_packets(3), 2000);
        let e = ogg_opus_to_wem(&mono, Some(&old)).unwrap();
        let w = Wem::parse(&e.bytes).unwrap();
        assert_eq!(w.u32(w.fmt.start + 0x14).unwrap(), Wem::parse(&old).unwrap().u32(w.fmt.start + 0x14).unwrap());
        let stereo = opus_ogg(2, 312, 0, 0, &celt_packets(3), 2000);
        assert!(matches!(ogg_opus_to_wem(&stereo, Some(&old)), Err(ConvertError::Invalid(r)) if r.contains("remix")));
        // Only the start of the old WEM (prefetch media) is enough to compare with.
        assert!(ogg_opus_to_wem(&mono, Some(&old[..old.len() - 20])).is_ok());
        // A PCM WEM made like an old one keeps its layout too.
        let pcm_old = pcm_wem(&[1, 2], 1, 8000, 0x4, false);
        let made = wav_to_wem(&wav(1, 1, 16, &[3, 0]), Some(&pcm_old)).unwrap().bytes;
        assert_eq!(&made[0x28..0x2C], &[4, 0, 0, 0]);
        let made = wav_to_wem(&wav(1, 1, 16, &[3, 0]), None).unwrap().bytes;
        assert_eq!(&made[0x28..0x2C], &0x4101u32.to_le_bytes(), "newer Wwise's form without a WEM to copy");
    }

    #[test]
    fn what_cant_be_made_an_opus_wem_says_why() {
        let gain = opus_ogg(1, 312, -512, 0, &celt_packets(2), 1500);
        assert!(ogg_opus_to_wem(&gain, None).unwrap().notes[0].contains("-2.0 dB"));
        let surround = opus_ogg(6, 312, 0, 1, &celt_packets(2), 1500);
        assert!(matches!(ogg_opus_to_wem(&surround, None), Err(ConvertError::Unsupported(r)) if r.contains("6 channels")));
        let too_long = opus_ogg(1, 312, 0, 0, &celt_packets(2), 960 * 3);
        assert!(matches!(ogg_opus_to_wem(&too_long, None), Err(ConvertError::Invalid(r)) if r.contains("doesn't fit")));
        let mut bad_crc = opus_ogg(1, 312, 0, 0, &celt_packets(2), 1500);
        *bad_crc.last_mut().unwrap() ^= 1;
        assert!(matches!(ogg_opus_to_wem(&bad_crc, None), Err(ConvertError::Invalid(r)) if r.contains("CRC")));
        let mut rng = audscan_fixtures::Rng::new(5);
        let vorbis = audscan_fixtures::ogg_stream(3, &audscan_fixtures::vorbis_head(1, 44100), &[(100, 500)], true, &mut rng);
        assert!(matches!(ogg_opus_to_wem(&vorbis, None), Err(ConvertError::Unsupported(r)) if r.contains("Ogg Vorbis")));
        assert!(matches!(ogg_opus_to_wem(b"RIFF....WAVE", None), Err(ConvertError::Invalid(r)) if r.contains("not an Ogg")));
    }
}
