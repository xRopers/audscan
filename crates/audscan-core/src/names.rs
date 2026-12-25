//! Names for Wwise sounds, which banks and packages know only by number.
//!
//! Two sources, used together:
//! - The banks' own object hierarchy (HIRC, [`crate::formats::hirc`]): which events play
//!   which media. [`Links::build`] follows each event's play actions down to the sounds and
//!   music tracks under their target, so a media ID gets the IDs of the events that play it,
//!   even when the event, its target and the sound sit in different banks of a folder.
//! - Name lists ([`Names`]): Wwise's own `SoundbanksInfo.xml` / `.json` (which games
//!   sometimes ship: they name every event, bank and media file, and say which media each
//!   event plays), its `.txt` lists, or any text with one name per line. Wwise's ID for a
//!   name is a hash of it ([`hirc::name_id`]), so any name in a list is matched wherever its
//!   ID turns up.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::format::{Container, Track};
use crate::manifest::AudioEntry;
use crate::formats::hirc::{self, Detail, Hirc};
use crate::scan::FoundAudio;

/// What names say about one Wwise file: its original name in the Wwise project (for media,
/// the source file it was made from; for a bank, the bank's name) and the events that play
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Naming {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wwise_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EventRef>,
}

impl Naming {
    pub fn is_empty(&self) -> bool {
        self.wwise_name.is_none() && self.events.is_empty()
    }

    /// The Wwise name as a short name: its last path part, without an audio file's
    /// extension (`Footstep_Gravel_01.wav` -> `Footstep_Gravel_01`). `None` if unnamed.
    pub fn short_name(&self) -> Option<&str> {
        let name = self.wwise_name.as_deref()?;
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let stem = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) => stem,
            _ => name,
        };
        Some(stem).filter(|s| !s.trim().is_empty())
    }

    /// `name  events: a, b (+3 more)`, for listings; empty if nothing is known.
    pub fn summary(&self, most: usize) -> String {
        let mut parts = Vec::new();
        if let Some(name) = &self.wwise_name {
            parts.push(name.clone());
        }
        if !self.events.is_empty() {
            let shown: Vec<String> = self.events.iter().take(most).map(EventRef::to_string).collect();
            let more = self.events.len().saturating_sub(most);
            let more = if more > 0 { format!(" (+{more} more)") } else { String::new() };
            parts.push(format!("events: {}{more}", shown.join(", ")));
        }
        parts.join("  ")
    }
}

/// Extensions [`Naming::short_name`] drops.
const AUDIO_EXTENSIONS: [&str; 10] = ["wav", "wem", "bnk", "ogg", "opus", "mp3", "flac", "aif", "aiff", "aifc"];

/// An event that plays a sound: its ID and, if a name list has it, its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EventRef {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl std::fmt::Display for EventRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.name {
            Some(name) => f.write_str(name),
            None => write!(f, "#{}", self.id),
        }
    }
}

/// Names by Wwise ID, from name lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    /// Events, banks, buses, states, switches...: anything Wwise names by a hash.
    pub names: HashMap<u32, String>,
    /// Media: the source file each was made from (`SoundbanksInfo` only).
    pub files: HashMap<u32, String>,
    /// Media ID -> the events that play it (`SoundbanksInfo` only).
    pub media_events: HashMap<u32, Vec<u32>>,
}

/// File names Wwise gives its bank lists; found in a scanned folder, they're read at once.
pub const INFO_FILES: [&str; 2] = ["soundbanksinfo.xml", "soundbanksinfo.json"];

impl Names {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.files.is_empty() && self.media_events.is_empty()
    }

    pub fn load(path: &Path) -> Result<Names> {
        let bytes = std::fs::read(path).map_err(crate::error::io_err(path))?;
        Ok(Names::parse(&String::from_utf8_lossy(&bytes)))
    }

    /// Read a `SoundbanksInfo.xml` / `.json`, or text with names in it (every word of every
    /// line is taken as a name, and so is each whole line: a list of names one per line, or
    /// Wwise's tab-separated `.txt` lists, both work).
    pub fn parse(text: &str) -> Names {
        let text = text.trim_start_matches('\u{feff}').trim_start();
        let mut names = Names::default();
        if text.starts_with('<') {
            names.read_xml(text);
        } else if text.starts_with('{') {
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(v) => names.read_json(&v, None),
                Err(_) => names.read_words(text),
            }
        } else {
            names.read_words(text);
        }
        names
    }

    pub fn merge(&mut self, other: Names) {
        for (id, name) in other.names {
            self.names.entry(id).or_insert(name);
        }
        for (id, name) in other.files {
            self.files.entry(id).or_insert(name);
        }
        for (media, events) in other.media_events {
            let list = self.media_events.entry(media).or_default();
            for e in events {
                if !list.contains(&e) {
                    list.push(e);
                }
            }
        }
    }

    fn add_name(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() {
            self.names.entry(hirc::name_id(name)).or_insert_with(|| name.to_string());
        }
    }

    fn read_words(&mut self, text: &str) {
        for line in text.lines() {
            self.add_name(line);
            for word in line.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                // A bare number is an ID, not a name.
                if !word.bytes().all(|b| b.is_ascii_digit()) {
                    self.add_name(word);
                }
            }
        }
    }

    /// `SoundbanksInfo.xml`: elements with an `Id` attribute, named by a `Name` attribute or a
    /// `ShortName` child; `File` elements are media; `MediaRef`s inside an `Event` are what
    /// it plays.
    fn read_xml(&mut self, text: &str) {
        // Elements with an Id still open, innermost last: (tag, id, named yet).
        let mut open: Vec<(String, u32, bool)> = Vec::new();
        let mut rest = text;
        while let Some(lt) = rest.find('<') {
            rest = &rest[lt + 1..];
            let Some(gt) = rest.find('>') else { break };
            let tag = &rest[..gt];
            let after = &rest[gt + 1..];
            rest = after;
            if let Some(name) = tag.strip_prefix('/') {
                if open.last().is_some_and(|(t, ..)| t == name.trim()) {
                    open.pop();
                }
                continue;
            }
            if tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            let self_closing = tag.ends_with('/');
            let tag = tag.trim_end_matches('/');
            let element = tag.split_whitespace().next().unwrap_or("");
            if element == "ShortName" {
                let text = after.split('<').next().unwrap_or("");
                if let Some((t, id, named)) = open.last_mut()
                    && !*named
                {
                    let text = unescape(text);
                    if t == "File" {
                        self.files.insert(*id, text);
                    } else {
                        self.names.entry(*id).or_insert(text);
                    }
                    *named = true;
                }
                continue;
            }
            let Some(id) = attribute(tag, "Id").and_then(|v| v.parse::<u32>().ok()) else { continue };
            if element == "MediaRef" {
                if let Some((_, event, _)) = open.iter().rev().find(|(t, ..)| t == "Event") {
                    let list = self.media_events.entry(id).or_default();
                    if !list.contains(event) {
                        list.push(*event);
                    }
                }
                continue;
            }
            let name = attribute(tag, "Name").map(|n| unescape(&n));
            if let Some(name) = &name {
                self.names.entry(id).or_insert_with(|| name.clone());
            }
            if !self_closing {
                open.push((element.to_string(), id, name.is_some()));
            }
        }
    }

    /// `SoundbanksInfo.json`: objects with an `Id`, named by `Name` or `ShortName`; those in
    /// a `Media` list are media; an event's `MediaRefs` are what it plays.
    fn read_json(&mut self, v: &serde_json::Value, key: Option<&str>) {
        use serde_json::Value;
        let id_of = |v: &Value| match v {
            Value::String(s) => s.parse::<u32>().ok(),
            Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
            _ => None,
        };
        match v {
            Value::Array(items) => items.iter().for_each(|i| self.read_json(i, key)),
            Value::Object(map) => {
                if let Some(id) = map.get("Id").and_then(id_of) {
                    let name = map.get("Name").and_then(Value::as_str);
                    let short = map.get("ShortName").and_then(Value::as_str);
                    match (key, name, short) {
                        (Some("Media"), _, Some(file)) => {
                            self.files.insert(id, file.to_string());
                        }
                        (_, Some(name), _) | (_, None, Some(name)) => {
                            self.names.entry(id).or_insert_with(|| name.to_string());
                        }
                        _ => {}
                    }
                    if let Some(Value::Array(refs)) = map.get("MediaRefs") {
                        for media in refs.iter().filter_map(|r| r.get("Id").and_then(id_of)) {
                            let list = self.media_events.entry(media).or_default();
                            if !list.contains(&id) {
                                list.push(id);
                            }
                        }
                    }
                }
                for (k, child) in map {
                    if k != "MediaRefs" {
                        self.read_json(child, Some(k));
                    }
                }
            }
            _ => {}
        }
    }
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + name.len()..];
        if before.is_some_and(char::is_whitespace)
            && let Some(value) = after.trim_start().strip_prefix('=')
        {
            let value = value.trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                return value[1..].split(quote).next().map(String::from);
            }
        }
        rest = after;
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Which events play which media, from the banks' object hierarchies.
#[derive(Debug, Clone, Default)]
pub struct Links {
    media_events: HashMap<u32, Vec<u32>>,
}

impl Links {
    /// Follow every event's play actions to the media under their targets. Objects are
    /// matched by ID across all the banks given; one ID can be in several banks, and a
    /// localized sound is in each language's bank with that language's media, so every
    /// copy counts.
    pub fn build(hircs: &[Hirc]) -> Links {
        let mut objects: HashMap<u32, Vec<&hirc::Object>> = HashMap::new();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for o in hircs.iter().flat_map(|h| &h.objects) {
            let copies = objects.entry(o.id).or_default();
            if copies.iter().any(|c| c.detail == o.detail && c.parent == o.parent) {
                continue;
            }
            copies.push(o);
            if let Some(parent) = o.parent.filter(|&p| p != 0) {
                let list = children.entry(parent).or_default();
                if !list.contains(&o.id) {
                    list.push(o.id);
                }
            }
        }
        let mut media_of: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut links = Links::default();
        let mut events: Vec<_> = objects.values().flatten().filter(|o| matches!(o.detail, Detail::Event { .. } | Detail::Dialogue { .. })).collect();
        events.sort_by_key(|o| o.id);
        for event in events {
            let mut found = HashSet::new();
            if let Detail::Dialogue { targets } = &event.detail {
                for &target in targets {
                    found.extend(media_under(target, &objects, &children, &mut media_of, &mut Vec::new()));
                }
            }
            let actions: &[u32] = match &event.detail {
                Detail::Event { actions } => actions,
                _ => &[],
            };
            for o in actions.iter().filter_map(|a| objects.get(a)).flatten() {
                let Detail::Action { action_type, target } = o.detail else { continue };
                // Play, and the old "play and continue".
                if matches!(action_type & 0xFF00, 0x0400 | 0x0500) {
                    found.extend(media_under(target, &objects, &children, &mut media_of, &mut Vec::new()));
                }
            }
            for media in found {
                let list = links.media_events.entry(media).or_default();
                if !list.contains(&event.id) {
                    list.push(event.id);
                }
            }
        }
        links
    }

    /// The events that play this media, in ID order.
    pub fn events(&self, media: u32) -> &[u32] {
        self.media_events.get(&media).map_or(&[], Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        self.media_events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.media_events.is_empty()
    }
}

/// The media an object plays: a sound's or music track's own, or those of every object
/// under it. `path` guards against loops.
fn media_under(
    id: u32,
    objects: &HashMap<u32, Vec<&hirc::Object>>,
    children: &HashMap<u32, Vec<u32>>,
    memo: &mut HashMap<u32, Vec<u32>>,
    path: &mut Vec<u32>,
) -> Vec<u32> {
    if let Some(m) = memo.get(&id) {
        return m.clone();
    }
    if path.contains(&id) || path.len() > 64 {
        return Vec::new();
    }
    let mut media = Vec::new();
    for o in objects.get(&id).into_iter().flatten() {
        match &o.detail {
            Detail::Sound { source } => media.push(*source),
            Detail::MusicTrack { sources, .. } => media.extend(sources),
            _ => {}
        }
    }
    path.push(id);
    for child in children.get(&id).into_iter().flatten() {
        for m in media_under(*child, objects, children, memo, path) {
            if !media.contains(&m) {
                media.push(m);
            }
        }
    }
    path.pop();
    memo.insert(id, media.clone());
    media
}

/// The object hierarchies of the banks a scan found in `data`: each BNK, and each bank
/// inside a package.
pub fn bank_hircs(data: &[u8], audio: &[FoundAudio]) -> Vec<Hirc> {
    let mut out = Vec::new();
    for a in audio {
        read_hircs(data, a.container, a.offset, a.info.size, &a.info.tracks, &mut out);
    }
    out
}

/// [`bank_hircs`] for a manifest's entries.
pub fn entry_hircs(data: &[u8], audio: &[AudioEntry]) -> Vec<Hirc> {
    let mut out = Vec::new();
    for a in audio {
        read_hircs(data, a.format, a.offset, a.size, &a.tracks, &mut out);
    }
    out
}

fn read_hircs(data: &[u8], container: Container, offset: u64, size: u64, tracks: &[Track], out: &mut Vec<Hirc>) {
    let Some(bytes) = usize::try_from(offset).ok().and_then(|o| data.get(o..o.checked_add(usize::try_from(size).ok()?)?)) else { return };
    match container {
        Container::Bnk => out.extend(hirc::read(bytes)),
        Container::Pck => {
            for t in tracks.iter().filter(|t| t.extension.as_deref() == Some("bnk")) {
                if let Some(b) = bytes.get(t.offset as usize..(t.offset + t.size) as usize) {
                    out.extend(hirc::read(b));
                }
            }
        }
        _ => {}
    }
}

impl Names {
    fn naming(&self, links: &Links, id: u32, bank: bool) -> Naming {
        let wwise_name = if bank { self.names.get(&id).cloned() } else { self.files.get(&id).cloned() };
        let mut ids: Vec<u32> = links.events(id).to_vec();
        for e in self.media_events.get(&id).into_iter().flatten() {
            if !ids.contains(e) {
                ids.push(*e);
            }
        }
        let mut events: Vec<EventRef> = ids.into_iter().map(|id| EventRef { id, name: self.names.get(&id).cloned() }).collect();
        // Named ones first, by name; then the rest by ID.
        events.sort_by(|a, b| (a.name.is_none(), &a.name, a.id).cmp(&(b.name.is_none(), &b.name, b.id)));
        Naming { wwise_name, events }
    }

    /// Fill in what's known about each Wwise file a scan found: the media in banks and
    /// packages, the banks in packages, and a whole WEM named `<ID>.wem` (`path` is the
    /// scanned file's).
    pub fn apply(&self, links: &Links, path: &Path, audio: &mut [FoundAudio]) {
        for a in audio {
            let loose = a.container == Container::Riff && a.info.wwise && a.offset == 0;
            self.apply_one(links, path, loose, &mut a.info.naming, &mut a.info.tracks);
        }
    }

    /// [`Names::apply`] for a manifest's entries (to name them again with more names).
    pub fn apply_entries(&self, links: &Links, path: &Path, entries: &mut [AudioEntry]) {
        for e in entries {
            let loose = e.format == Container::Riff && e.wwise && e.offset == 0;
            self.apply_one(links, path, loose, &mut e.naming, &mut e.tracks);
        }
    }

    fn apply_one(&self, links: &Links, path: &Path, loose: bool, naming: &mut Naming, tracks: &mut [Track]) {
        if loose {
            if let Some(id) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) {
                *naming = self.naming(links, id, false);
            }
            return;
        }
        for t in tracks {
            apply_track(self, links, t);
        }
    }
}

fn apply_track(names: &Names, links: &Links, t: &mut Track) {
    let Some(id) = t.id.and_then(|id| u32::try_from(id).ok()) else { return };
    match t.extension.as_deref() {
        Some("wem") => t.naming = names.naming(links, id, false),
        Some("bnk") => {
            // A name the bank gives itself (`STID`) stays when the lists don't know it.
            let own = t.naming.wwise_name.take();
            t.naming = names.naming(links, id, true);
            t.naming.wwise_name = t.naming.wwise_name.take().or(own);
        }
        _ => {}
    }
}

/// Wwise's `SoundbanksInfo` files in a file's folder, or else the nearest of the two above
/// it (games keep banks in a folder under it, or one per language).
pub fn info_files_near(file: &Path) -> Vec<PathBuf> {
    let Ok(full) = file.canonicalize() else { return Vec::new() };
    // Windows gives `\\?\` paths back; those print badly and the plain form works.
    let full = PathBuf::from(full.to_string_lossy().trim_start_matches(r"\\?\").to_string());
    for dir in full.ancestors().skip(1).take(3) {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut found: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.file_name().is_some_and(|n| INFO_FILES.contains(&n.to_string_lossy().to_lowercase().as_str())))
            .collect();
        if !found.is_empty() {
            found.sort();
            return found;
        }
    }
    Vec::new()
}

/// Name what a scan of one file found: events from its own banks, names from `names` and
/// from any `SoundbanksInfo` file near it ([`info_files_near`]). Returns the files read.
pub fn name_file(path: &Path, data: &[u8], audio: &mut [FoundAudio], names: Names) -> Result<Vec<PathBuf>> {
    let named = NamedFile::new(path, data, audio, names)?;
    named.names.apply(&named.links, path, audio);
    Ok(named.info_files)
}

/// What [`name_file`] works from, kept to name a file's audio again with more names.
#[derive(Debug, Clone, Default)]
pub struct NamedFile {
    pub links: Links,
    /// The names given, and those of the `SoundbanksInfo` files read.
    pub names: Names,
    pub info_files: Vec<PathBuf>,
}

impl NamedFile {
    pub fn new(path: &Path, data: &[u8], audio: &[FoundAudio], mut names: Names) -> Result<NamedFile> {
        let info_files = info_files_near(path);
        for f in &info_files {
            names.merge(Names::load(f)?);
        }
        Ok(NamedFile { links: Links::build(&bank_hircs(data, audio)), names, info_files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bank of `version` whose HIRC holds the objects given as (type, body).
    fn bank(version: u32, objects: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut hirc = (objects.len() as u32).to_le_bytes().to_vec();
        for (kind, body) in objects {
            hirc.push(*kind);
            hirc.extend((body.len() as u32).to_le_bytes());
            hirc.extend(body);
        }
        let mut out = b"BKHD".to_vec();
        out.extend(8u32.to_le_bytes());
        out.extend(version.to_le_bytes());
        out.extend(hirc::name_id("Test_Bank").to_le_bytes());
        out.extend(b"HIRC");
        out.extend((hirc.len() as u32).to_le_bytes());
        out.extend(hirc);
        out
    }

    fn le(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// NodeBaseParams up to the parent: no effects, no bus.
    fn node(version: u32, parent: u32) -> Vec<u8> {
        let mut b = vec![0, 0];
        if version >= 137 {
            b.extend([0, 0]);
        }
        if (90..=145).contains(&version) {
            b.push(0);
        }
        b.extend(le(&[0, parent]));
        b.extend([0; 8]); // the rest of the node, not read
        b
    }

    fn sound(version: u32, id: u32, source: u32, parent: u32) -> Vec<u8> {
        let mut b = le(&[id, 0x0004_0001]);
        if version <= 89 {
            // Streamed: no offset or size in memory.
            b.extend(le(&[1, source, source]));
        } else {
            b.push(0);
            b.extend(le(&[source, 7, 1000]));
        }
        b.push(0);
        b.extend(node(version, parent));
        b
    }

    fn objects(version: u32) -> Vec<(u8, Vec<u8>)> {
        let event = hirc::name_id("Play_Footstep");
        let mut container = le(&[100]);
        container.extend(node(version, 0));
        let mut play = le(&[300]);
        play.extend(if version <= 56 { 0x0004_0003u32.to_le_bytes().to_vec() } else { 0x0403u16.to_le_bytes().to_vec() });
        play.extend(le(&[100]));
        let mut ev = le(&[event]);
        ev.extend(if version <= 122 { 1u32.to_le_bytes().to_vec() } else { vec![1] });
        ev.extend(le(&[300]));
        // A dialogue event, depth 1: the root with two leaves playing sounds 201 and 202.
        let mut dialogue = le(&[hirc::name_id("VO_Greeting"), 1, hirc::name_id("Speaker")]);
        dialogue.extend(36u32.to_le_bytes());
        dialogue.extend([100, 0]);
        dialogue.extend(le(&[0]));
        dialogue.extend([1, 0, 2, 0, 50, 0, 100, 0]);
        for (key, target) in [(11, 201), (12, 202)] {
            dialogue.extend(le(&[key, target]));
            dialogue.extend([50, 0, 100, 0]);
        }
        vec![
            (hirc::kind::ACTOR_MIXER, container),
            (hirc::kind::SOUND, sound(version, 200, 555, 100)),
            (hirc::kind::SOUND, sound(version, 201, 556, 0)),
            (hirc::kind::SOUND, sound(version, 202, 557, 0)),
            (hirc::kind::ACTION, play),
            (hirc::kind::EVENT, ev),
            (hirc::kind::DIALOGUE_EVENT, dialogue),
        ]
    }

    #[test]
    fn events_reach_their_media_in_old_and_new_banks() {
        for version in [62, 154] {
            let data = bank(version, &objects(version));
            let h = hirc::read(&data).unwrap();
            assert_eq!((h.version, h.bank_id, h.unread), (version, hirc::name_id("Test_Bank"), 0), "v{version}");
            let links = Links::build(&[h]);
            assert_eq!(links.events(555), [hirc::name_id("Play_Footstep")], "v{version}");
            assert_eq!(links.events(556), [hirc::name_id("VO_Greeting")], "v{version}");
            assert_eq!(links.events(557), [hirc::name_id("VO_Greeting")], "v{version}");
            assert!(links.events(999).is_empty());

            let names = Names::parse("Play_Footstep\nVO_Greeting\n");
            let mut t = Track { id: Some(555), extension: Some("wem".into()), ..Track::default() };
            apply_track(&names, &links, &mut t);
            assert_eq!(t.naming.summary(3), "events: Play_Footstep");
        }
    }

    #[test]
    fn the_name_hash_is_wwises() {
        // Bank IDs in real banks are the hash of their file names.
        assert_eq!(hirc::name_id("Init"), 1_355_168_291);
        assert_eq!(hirc::name_id("init"), hirc::name_id("INIT"));
    }

    #[test]
    fn soundbanks_info_files_and_lists_are_read() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<SoundBanksInfo SchemaVersion="16">
  <SoundBanks>
    <SoundBank Id="1920766" Language="SFX">
      <ShortName>AFK_Bank</ShortName>
      <Media>
        <File Id="426191996" Language="SFX"><ShortName>Doubt_Start.wav</ShortName></File>
      </Media>
      <Events>
        <Event Id="4256144094" Name="Play_Doubt &amp; Start"><MediaRefs><MediaRef Id="426191996"/></MediaRefs></Event>
      </Events>
    </SoundBank>
  </SoundBanks>
</SoundBanksInfo>"#;
        let n = Names::parse(xml);
        assert_eq!(n.names[&1920766], "AFK_Bank");
        assert_eq!(n.files[&426191996], "Doubt_Start.wav");
        assert_eq!(n.names[&4256144094], "Play_Doubt & Start");
        assert_eq!(n.media_events[&426191996], [4256144094]);

        let json = r#"{"SoundBanksInfo":{"SoundBanks":[{"Id":"1920766","ShortName":"AFK_Bank",
            "Media":[{"Id":"426191996","ShortName":"Doubt_Start.wav"}],
            "Events":[{"Id":"4256144094","Name":"Play_Doubt","MediaRefs":[{"Id":"426191996"}]}]}]}}"#;
        let n = Names::parse(json);
        assert_eq!(n.names[&1920766], "AFK_Bank");
        assert_eq!(n.files[&426191996], "Doubt_Start.wav");
        assert_eq!(n.names[&4256144094], "Play_Doubt");
        assert_eq!(n.media_events[&426191996], [4256144094]);

        // Wwise's tab-separated lists, and plain names.
        let n = Names::parse("4256144094\tPlay_Doubt\t20\tOneShot\nStop_All\n");
        assert_eq!(n.names[&hirc::name_id("Play_Doubt")], "Play_Doubt");
        assert_eq!(n.names[&hirc::name_id("Stop_All")], "Stop_All");
        assert!(!n.names.values().any(|v| v == "20"));
    }
}
