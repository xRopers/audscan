//! Prefetch media: a bank keeps the start of a streamed WEM so the sound can start before
//! the stream does. Wwise cuts it after the first whole packet (or block) that brings the
//! audio to the sound's prefetch length, 100 ms unless changed: all 428 in Aniimo's banks
//! (Vorbis), and in BioShock Infinite's 300 of 300 IMA and 296 of 300 Vorbis checked,
//! are exactly that long a start of the streamed file.

use super::opus::packet_samples;
use super::wem::Wem;
use super::{ConvertError, vorbis};

/// How much of a new WEM to keep as prefetch media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prefetch {
    /// Bytes from the start of the new WEM.
    pub len: usize,
    /// What it holds, for a note.
    pub description: String,
}

/// The prefetch media to keep of `full` (a whole WEM) in place of `old` (the prefetch
/// media it replaces): the same length of audio, cut after a whole packet. When the old
/// prefetch reads as Wwise's default 100 ms, the new one is cut at 100 ms too.
pub(crate) fn prefetch_len(full: &[u8], old: &[u8]) -> Result<Prefetch, ConvertError> {
    let new = Wem::parse(full)?;
    let was = Wem::parse_prefix(old)?;
    let old_ends = packet_ends(&was)?;
    let old_ends: Vec<u64> = old_ends.iter().filter(|(end, _)| *end <= old.len()).map(|&(_, s)| s).collect();
    let (have, less) = (old_ends.last().copied().unwrap_or(0), old_ends.iter().rev().nth(1).copied().unwrap_or(0));
    let rate = |w: &Wem| u64::from(w.sample_rate.max(1));
    let tenth = |w: &Wem| rate(w).div_ceil(10);
    let (target, why) = if less < tenth(&was) && have >= tenth(&was) {
        (tenth(&new), "Wwise's default prefetch length, as the old one")
    } else {
        ((have * rate(&new)).div_ceil(rate(&was)), "at least as long as the old one")
    };
    let ends = packet_ends(&new)?;
    let ms = |samples: u64| samples as f64 * 1000.0 / rate(&new) as f64;
    Ok(match ends.iter().find(|&&(_, s)| s >= target) {
        Some(&(len, samples)) if len < full.len() => Prefetch {
            len,
            description: format!("the first {len} of its {} bytes, {:.0} ms of audio ({why})", full.len(), ms(samples)),
        },
        _ => Prefetch {
            len: full.len(),
            description: format!("all {} bytes: the sound is no longer than the old prefetch", full.len()),
        },
    })
}

/// Where each whole audio packet or block ends (an offset in the file) and the samples
/// decoded up to it. Reads prefetch media too, stopping at the end of what's there.
pub(crate) fn packet_ends(w: &Wem) -> Result<Vec<(usize, u64)>, ConvertError> {
    let blocks = |bytes: usize, samples: u64| {
        if bytes == 0 {
            return Err(ConvertError::Invalid("the block size is 0".into()));
        }
        let n = w.body.len() / bytes;
        Ok((1..=n).map(|k| (w.body.start + k * bytes, k as u64 * samples)).collect())
    };
    let (channels, align) = (usize::from(w.channels.max(1)), usize::from(w.block_align));
    match w.tag {
        0xFFFF => vorbis::packet_ends(w),
        0x3041 => {
            let seek = w.seek.clone().ok_or_else(|| ConvertError::Invalid("no seek chunk listing the Opus packets".into()))?;
            let (mut pos, mut samples, mut ends) = (w.body.start, 0, Vec::new());
            for at in seek.step_by(2) {
                let size = usize::from(w.u16(at)?);
                let Some(packet) = w.data.get(pos..pos + size).filter(|_| pos + size <= w.body.end) else { break };
                samples += packet_samples(packet)?;
                pos += size;
                ends.push((pos, samples));
            }
            Ok(ends)
        }
        0x0001 | 0x0003 | 0xFFFE => blocks(align, 1),
        0x0002 => blocks(align, 64),
        0x8311 if align / channels >= 5 => blocks(align, 2 + (align / channels - 5) as u64 * 2),
        tag => Err(ConvertError::Unsupported(format!("cutting prefetch media of codec {tag:#06x}"))),
    }
}
