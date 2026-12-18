//! Wwise's object hierarchy: a SoundBank's HIRC section, read just far enough to tie media
//! to the game's events. Sounds and music tracks name their media (source IDs); every node
//! names its parent (actor-mixers, containers, music segments...); actions name the node
//! they act on; events list their actions. Layouts follow the bank version (as wwiser
//! documents them); an object that doesn't read is kept with its ID and type only.

use crate::formats::bnk::header_and_hirc;

/// HIRC object types (the same numbers in every bank version for these).
pub mod kind {
    pub const SOUND: u8 = 0x02;
    pub const ACTION: u8 = 0x03;
    pub const EVENT: u8 = 0x04;
    pub const RAN_SEQ: u8 = 0x05;
    pub const SWITCH: u8 = 0x06;
    pub const ACTOR_MIXER: u8 = 0x07;
    pub const LAYER: u8 = 0x09;
    pub const MUSIC_SEGMENT: u8 = 0x0A;
    pub const MUSIC_TRACK: u8 = 0x0B;
    pub const MUSIC_SWITCH: u8 = 0x0C;
    pub const MUSIC_RAN_SEQ: u8 = 0x0D;
    pub const DIALOGUE_EVENT: u8 = 0x0F;
}

/// Action types (the high byte; the low byte is the scope).
pub const ACTION_PLAY: u16 = 0x0400;

#[derive(Debug, Clone, PartialEq)]
pub struct Hirc {
    pub version: u32,
    /// The bank's ID: the hash of its name.
    pub bank_id: u32,
    pub objects: Vec<Object>,
    /// Objects of the types read here whose fields didn't read.
    pub unread: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub id: u32,
    pub kind: u8,
    /// The node it sits under (0: none), for the node types.
    pub parent: Option<u32>,
    pub detail: Detail,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Detail {
    None,
    /// The media it plays.
    Sound { source: u32 },
    /// Its media, and where each plays in the track (a source can be cut short or start
    /// late: the clip says).
    MusicTrack { sources: Vec<u32>, clips: Vec<Clip> },
    Event { actions: Vec<u32> },
    Action { action_type: u16, target: u32 },
    /// A dialogue event: the objects its decision tree can play (its leaves).
    Dialogue { targets: Vec<u32> },
}

/// One clip of a music track: a source placed on the track's timeline, in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub source: u32,
    pub play_at: f64,
    pub begin_trim: f64,
    pub end_trim: f64,
    /// The source's own length.
    pub source_duration: f64,
}

/// The music tracks that place media `source` in a clip, with those clips (a track and a
/// clip once each, though localized banks repeat them).
pub fn clips_of<'a>(hircs: impl IntoIterator<Item = &'a Hirc>, source: u32) -> Vec<(u32, &'a Clip)> {
    let mut out: Vec<(u32, &Clip)> = Vec::new();
    for o in hircs.into_iter().flat_map(|h| &h.objects) {
        if let Detail::MusicTrack { clips, .. } = &o.detail {
            for c in clips.iter().filter(|c| c.source == source) {
                if !out.iter().any(|(id, seen)| *id == o.id && *seen == c) {
                    out.push((o.id, c));
                }
            }
        }
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    be: bool,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let bytes = self.data.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(bytes)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let b: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(if self.be { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
    }

    fn u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(if self.be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }

    fn f64(&mut self) -> Option<f64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(if self.be { f64::from_be_bytes(b) } else { f64::from_le_bytes(b) })
    }

    /// Newer banks' variable-length count: 7 bits a byte, most significant first, the top
    /// bit set on every byte but the last.
    fn var(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..5 {
            let b = self.u8()?;
            value = (value << 7) | u32::from(b & 0x7F);
            if b & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// A count of `size`-byte items that must fit in what's left.
    fn count(&mut self, n: u32, size: usize) -> Option<usize> {
        let n = n as usize;
        (n.checked_mul(size)? <= self.data.len() - self.pos).then_some(n)
    }
}

/// Read a SoundBank's HIRC section, if it has one.
pub fn read(bank: &[u8]) -> Option<Hirc> {
    let (version, bank_id, be, body) = header_and_hirc(bank)?;
    let body = body?;
    let mut r = Reader { data: body, pos: 0, be };
    let count = r.u32()?;
    let mut objects = Vec::new();
    let mut unread = 0;
    for _ in 0..count {
        let kind = if version <= 48 { r.u32()? as u8 } else { r.u8()? };
        let size = r.u32()? as usize;
        let item = r.take(size)?;
        let mut o = Reader { data: item, pos: 0, be };
        let Some(id) = o.u32() else { continue };
        let (parent, detail, known) = match read_object(&mut o, kind, version) {
            Some((parent, detail)) => (parent, detail, true),
            None => (None, Detail::None, !is_read(kind)),
        };
        if !known {
            unread += 1;
        }
        objects.push(Object { id, kind, parent, detail });
    }
    Some(Hirc { version, bank_id, objects, unread })
}

fn is_read(k: u8) -> bool {
    matches!(
        k,
        kind::SOUND
            | kind::ACTION
            | kind::EVENT
            | kind::RAN_SEQ
            | kind::SWITCH
            | kind::ACTOR_MIXER
            | kind::LAYER
            | kind::MUSIC_SEGMENT
            | kind::MUSIC_TRACK
            | kind::MUSIC_SWITCH
            | kind::MUSIC_RAN_SEQ
            | kind::DIALOGUE_EVENT
    )
}

fn read_object(r: &mut Reader, k: u8, v: u32) -> Option<(Option<u32>, Detail)> {
    Some(match k {
        kind::SOUND => {
            let source = source(r, v)?;
            (Some(parent(r, v)?), Detail::Sound { source })
        }
        kind::MUSIC_TRACK => {
            let (sources, clips) = music_track(r, v)?;
            (Some(parent(r, v)?), Detail::MusicTrack { sources, clips })
        }
        kind::RAN_SEQ | kind::SWITCH | kind::ACTOR_MIXER | kind::LAYER => (Some(parent(r, v)?), Detail::None),
        kind::MUSIC_SEGMENT | kind::MUSIC_SWITCH | kind::MUSIC_RAN_SEQ => {
            if v > 89 {
                r.u8()?; // music node flags
            }
            (Some(parent(r, v)?), Detail::None)
        }
        kind::EVENT => {
            if v > 154 {
                r.take(1 + 2 + 4)?;
            }
            let n = if v <= 122 { r.u32()? } else { r.var()? };
            let n = r.count(n, 4)?;
            let actions = (0..n).map(|_| r.u32()).collect::<Option<_>>()?;
            (None, Detail::Event { actions })
        }
        kind::ACTION => {
            let action_type = if v <= 56 { r.u32()? as u16 } else { r.u16()? };
            (None, Detail::Action { action_type, target: r.u32()? })
        }
        kind::DIALOGUE_EVENT => (None, Detail::Dialogue { targets: dialogue(r)? }),
        _ => return None,
    })
}

/// A dialogue event's decision tree, after its ID: the depth (one argument per level), the
/// arguments' IDs, maybe a type byte for each (newer banks), the tree's size, probability
/// and mode bytes (where these sit varies, so the size is found by where the tree must end:
/// at the object's end), then 12-byte nodes: a key, then the first child's index and the
/// child count, or at the last level the object played; then weight and probability.
fn dialogue(r: &mut Reader) -> Option<Vec<u32>> {
    let start = r.pos;
    let left = r.data.len();
    // Probability may come first in newer banks.
    for skip in [0usize, 1] {
        r.pos = start + skip;
        let Some(depth) = r.u32() else { continue };
        if depth == 0 || depth > 64 {
            continue;
        }
        let Some(_) = r.take(depth as usize * 4) else { continue };
        let after_ids = r.pos;
        for extra in [0, depth as usize] {
            r.pos = after_ids + extra;
            let Some(size) = r.u32() else { continue };
            let size = size as usize;
            if !size.is_multiple_of(12) || size == 0 {
                continue;
            }
            for flags in [2usize, 1, 0] {
                if r.pos + flags + size == left {
                    let base = r.pos + flags;
                    return dialogue_tree(&r.data[base..], depth, r.be);
                }
            }
        }
    }
    None
}

fn dialogue_tree(nodes: &[u8], depth: u32, be: bool) -> Option<Vec<u32>> {
    let count = nodes.len() / 12;
    let u16_at = |p: usize| { let b = [nodes[p], nodes[p + 1]]; if be { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) } };
    let u32_at = |p: usize| { let b: [u8; 4] = nodes[p..p + 4].try_into().unwrap(); if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) } };
    let mut targets = Vec::new();
    let mut stack = vec![(0usize, 0u32)];
    let mut seen = 0;
    while let Some((i, level)) = stack.pop() {
        seen += 1;
        if i >= count || seen > count {
            return None;
        }
        let at = i * 12 + 4;
        if level == depth {
            let target = u32_at(at);
            if target != 0 && !targets.contains(&target) {
                targets.push(target);
            }
            continue;
        }
        let (first, n) = (usize::from(u16_at(at)), usize::from(u16_at(at + 2)));
        if first + n > count || (n > 0 && first <= i) {
            return None;
        }
        stack.extend((first..first + n).map(|c| (c, level + 1)));
    }
    Some(targets)
}

/// A sound's or music track's media: AkBankSourceData. Returns the source (media) ID.
fn source(r: &mut Reader, v: u32) -> Option<u32> {
    if v <= 46 {
        return None;
    }
    let plugin = r.u32()?;
    let stream = if v <= 89 { r.u32()? } else { u32::from(r.u8()?) };
    let id = r.u32()?;
    match v {
        // Streamed media (type 1) have neither an offset nor a size in memory here: seen in
        // version 62 banks (BioShock Infinite).
        ..=89 => {
            r.u32()?; // file ID
            if stream != 1 {
                r.u32()?; // offset
                r.u32()?; // in-memory size
            }
        }
        90..=112 => {
            r.u32()?;
            if stream != 2 {
                r.u32()?;
            }
            r.u32()?;
        }
        113..=150 => {
            r.u32()?;
        }
        _ => {
            r.u32()?; // cache ID
            r.u32()?;
        }
    }
    r.u8()?; // source bits
    let plugin_type = plugin & 0x0F;
    if plugin_type == 2 || (v <= 126 && plugin_type == 5) {
        let size = r.u32()? as usize;
        r.take(size)?;
    }
    Some(id)
}

/// The start of NodeBaseParams, up to the direct parent's ID.
fn parent(r: &mut Reader, v: u32) -> Option<u32> {
    if v <= 48 {
        return None;
    }
    r.u8()?; // override the parent's effects
    let fx = r.u8()?;
    if fx > 0 {
        r.u8()?; // bypass bits
    }
    r.take(usize::from(fx) * if v <= 145 { 7 } else { 6 })?;
    if v >= 137 {
        r.u8()?; // override the parent's metadata
        let n = r.u8()?;
        r.take(usize::from(n) * 6)?;
    }
    if (90..=145).contains(&v) {
        r.u8()?; // override attachment params
    }
    r.u32()?; // output bus
    r.u32()
}

fn music_track(r: &mut Reader, v: u32) -> Option<(Vec<u32>, Vec<Clip>)> {
    if (90..=152).contains(&v) {
        r.u8()?;
    }
    let n = r.u32()?;
    let n = r.count(n, 14)?;
    let sources = (0..n).map(|_| source(r, v)).collect::<Option<Vec<_>>>()?;
    if v > 152 {
        r.u8()?;
    }
    let n = r.u32()?;
    let n = r.count(n, 40)?;
    let mut clips = Vec::with_capacity(n);
    for _ in 0..n {
        r.u32()?; // track
        let source = r.u32()?;
        if v > 150 {
            r.u32()?; // cache ID
        }
        if v > 132 {
            r.u32()?; // event
        }
        let (play_at, begin_trim, end_trim, source_duration) = (r.f64()?, r.f64()?, r.f64()?, r.f64()?);
        clips.push(Clip { source, play_at, begin_trim, end_trim, source_duration });
    }
    if n > 0 {
        r.u32()?; // sub-tracks
    }
    if v > 62 {
        let n = r.u32()?;
        for _ in 0..r.count(n, 12)? {
            r.take(8)?;
            let points = r.u32()?;
            let points = r.count(points, 12)?;
            r.take(points * 12)?;
        }
    }
    Some((sources, clips))
}

/// Wwise's ID for a name (an event, bank, bus, state, switch or game parameter): the
/// 32-bit FNV-1 hash of the name in lowercase.
pub fn name_id(name: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for b in name.bytes() {
        hash = hash.wrapping_mul(16_777_619) ^ u32::from(b.to_ascii_lowercase());
    }
    hash
}
