//! Directory input: every file under a folder, scanned in parallel, then extracted and
//! packed file by file. A directory manifest (version 2) holds a version 1 manifest for
//! each file with audio, its source path relative to the folder; extract writes each
//! file's audio to `<out>/<relative path>/` (a folder named like the file), so pack finds
//! each file's edits there.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, io_err};
use crate::format::Container;
use crate::formats::hirc::Hirc;
use crate::input;
use crate::names::{INFO_FILES, Links, Names, bank_hircs};
use crate::pack::{AudioEdit, Edits};
use crate::manifest::{Manifest, SourceInfo};
use crate::scan::{FoundAudio, Rejected, ScanOptions, scan};

pub const DIR_MANIFEST_VERSION: u32 = 2;

/// What a scan of a folder found: a manifest per file with audio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirManifest {
    pub version: u32,
    /// The folder scanned.
    pub root: String,
    pub scan_options: ScanOptions,
    /// Files scanned, with audio or not.
    pub scanned: usize,
    /// One per file with audio, in path order; each `source.path` is relative to `root`,
    /// with `/` between folders.
    pub files: Vec<Manifest>,
}

/// A manifest file of either kind.
#[derive(Debug, Clone, PartialEq)]
pub enum AnyManifest {
    File(Manifest),
    Dir(DirManifest),
}

impl AnyManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(io_err(path))?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        match value["version"].as_u64() {
            Some(v) if v == u64::from(DIR_MANIFEST_VERSION) => Ok(Self::Dir(serde_json::from_value(value)?)),
            _ => Manifest::from_json(&text).map(Self::File),
        }
    }
}

impl DirManifest {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("manifest serialization cannot fail")
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        fs::write(path, self.to_json() + "\n").map_err(io_err(path))
    }

    /// The manifest of the file at `relative` (as [`relative_name`] writes it).
    pub fn file(&self, relative: &str) -> Option<&Manifest> {
        self.files.iter().find(|m| m.source.path == relative)
    }
}

/// One file of a folder scan.
#[derive(Debug, Clone, PartialEq)]
pub struct FileScan {
    /// Relative to the folder.
    pub path: PathBuf,
    pub manifest: Manifest,
    /// As found (the manifest's entries, with more detail).
    pub audio: Vec<FoundAudio>,
    pub rejected: Vec<Rejected>,
}

/// What [`scan_dir`] found.
#[derive(Debug)]
pub struct DirScan {
    /// Every file scanned, in path order (with audio or not).
    pub files: Vec<FileScan>,
    /// Files that couldn't be read.
    pub errors: Vec<(PathBuf, Error)>,
    pub bytes: u64,
    /// The object hierarchies of every bank found, for [`Links`].
    pub hircs: Vec<Hirc>,
    /// Names from Wwise's `SoundbanksInfo` files found in the folder (and any added by
    /// [`DirScan::add_names`]).
    pub names: Names,
    /// The `SoundbanksInfo` files read.
    pub info_files: Vec<PathBuf>,
}

impl DirScan {
    /// Name the Wwise sounds found from `extra` too (a name list from the user).
    pub fn add_names(&mut self, extra: Names) {
        self.names.merge(extra);
        self.apply_names();
    }

    /// Fill in each file's Wwise names and events (see [`crate::names`]), across the folder.
    fn apply_names(&mut self) {
        let links = Links::build(&self.hircs);
        if links.is_empty() && self.names.is_empty() {
            return;
        }
        for f in &mut self.files {
            self.names.apply(&links, &f.path, &mut f.audio);
            f.manifest = Manifest::new(f.manifest.source.clone(), f.manifest.scan_options.clone(), &f.audio);
        }
    }

    /// The directory manifest: the files with audio.
    pub fn manifest(&self, root: &Path, scan_options: ScanOptions) -> DirManifest {
        DirManifest {
            version: DIR_MANIFEST_VERSION,
            root: root.display().to_string(),
            scan_options,
            scanned: self.files.len(),
            files: self.files.iter().filter(|f| !f.manifest.audio.is_empty()).map(|f| f.manifest.clone()).collect(),
        }
    }
}

/// `sub/game.pak` for a path relative to the folder: `/` between folders on every system.
pub fn relative_name(relative: &Path) -> String {
    relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// A relative name from a manifest as a path under `base`, if it is a plain relative path
/// (no `..`, no root or drive).
pub fn under(base: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    path.components().all(|c| matches!(c, Component::Normal(_))).then(|| base.join(path))
}

/// Every file under `root`, relative to it and sorted, leaving out the folders in `skip`
/// (an output folder inside the input, say). Links aren't followed.
pub fn list_files(root: &Path, skip: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let skip: Vec<PathBuf> = skip.iter().filter_map(|p| fs::canonicalize(p).ok()).collect();
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let full = root.join(&folder);
        if fs::canonicalize(&full).is_ok_and(|c| skip.contains(&c)) {
            continue;
        }
        for entry in fs::read_dir(&full).map_err(io_err(&full))? {
            let entry = entry.map_err(io_err(&full))?;
            let kind = entry.file_type().map_err(io_err(&entry.path()))?;
            let relative = folder.join(entry.file_name());
            if kind.is_dir() {
                folders.push(relative);
            } else if kind.is_file() {
                files.push(relative);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Scan every file under `root` (but those in `skip`), several at a time.
pub fn scan_dir(root: &Path, opts: &ScanOptions, skip: &[PathBuf]) -> Result<DirScan> {
    let paths = list_files(root, skip)?;
    let results: Vec<_> = paths
        .into_par_iter()
        .map(|relative| {
            let full = root.join(&relative);
            let result = input::open(&full).map(|data| {
                let report = scan(&data, opts);
                let hircs = bank_hircs(&data, &report.audio);
                let lower = relative.file_name().map(|n| n.to_string_lossy().to_lowercase());
                let info = lower.filter(|n| INFO_FILES.contains(&n.as_str())).map(|_| Names::parse(&String::from_utf8_lossy(&data)));
                let source = SourceInfo::describe(Path::new(&relative_name(&relative)), &data);
                let manifest = Manifest::new(source, opts.clone(), &report.audio);
                (FileScan { path: relative.clone(), manifest, audio: report.audio, rejected: report.rejected }, data.len() as u64, hircs, info)
            });
            (relative, result)
        })
        .collect();
    let mut out = DirScan { files: Vec::new(), errors: Vec::new(), bytes: 0, hircs: Vec::new(), names: Names::default(), info_files: Vec::new() };
    for (relative, result) in results {
        match result {
            Ok((file, bytes, hircs, info)) => {
                out.bytes += bytes;
                out.hircs.extend(hircs);
                if let Some(names) = info {
                    out.names.merge(names);
                    out.info_files.push(file.path.clone());
                }
                out.files.push(file);
            }
            Err(e) => out.errors.push((relative, e)),
        }
    }
    out.apply_names();
    Ok(out)
}

/// Where a file holds a streamed Wwise sound: the whole file (a loose `<ID>.wem`, as Wwise
/// writes streamed media), a WEM in a package, or prefetch media in a bank (its start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPlace {
    /// The sound's Wwise ID.
    pub sound: u64,
    /// The manifest entry.
    pub audio: u32,
    /// The track, for a package or bank.
    pub track: Option<usize>,
    pub prefetch: bool,
    /// A package's language for it (lowercase; none for `sfx`).
    pub language: Option<String>,
}

/// Every place `m` holds a streamed sound.
pub fn stream_places(m: &Manifest) -> Vec<StreamPlace> {
    let mut out = Vec::new();
    for a in &m.audio {
        match a.format {
            Container::Riff if a.wwise && a.offset == 0 && a.size == m.source.size => {
                let name = m.source.path.rsplit('/').next().unwrap_or_default();
                let stem = name.len().checked_sub(4).filter(|&n| name[n..].eq_ignore_ascii_case(".wem")).map(|n| &name[..n]);
                if let Some(sound) = stem.and_then(|s| s.parse().ok()) {
                    out.push(StreamPlace { sound, audio: a.id, track: None, prefetch: false, language: None });
                }
            }
            Container::Pck | Container::Bnk => {
                for (i, t) in a.tracks.iter().enumerate() {
                    let prefetch = t.note.as_deref().is_some_and(|n| n.starts_with("prefetch"));
                    let streamed = if a.format == Container::Pck { t.extension.as_deref() == Some("wem") } else { prefetch };
                    if let (true, Some(sound)) = (streamed, t.id) {
                        let language = t.language.as_deref().map(str::to_lowercase).filter(|l| l != "sfx");
                        out.push(StreamPlace { sound, audio: a.id, track: Some(i), prefetch, language });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn edit_at<'a>(edits: &'a Edits, p: &StreamPlace) -> Option<&'a [u8]> {
    match (edits.get(&p.audio)?, p.track) {
        (AudioEdit::File(bytes), None) => Some(bytes),
        (AudioEdit::Tracks(tracks), Some(t)) => tracks.get(&t).map(Vec::as_slice),
        _ => None,
    }
}

/// Prefetch media given already cut: a RIFF header saying more than is there.
fn is_cut(bytes: &[u8]) -> bool {
    let size = |b: [u8; 4], be: bool| if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) } as usize;
    match bytes.get(..8) {
        Some([b'R', b'I', b'F', b'F', s @ ..]) => 8 + size(s.try_into().unwrap(), false) > bytes.len(),
        Some([b'R', b'I', b'F', b'X', s @ ..]) => 8 + size(s.try_into().unwrap(), true) > bytes.len(),
        _ => false,
    }
}

/// Give every place of a streamed sound the edit made at one of them: a streamed WEM (in a
/// package or loose) edited means its prefetch media in banks change too, and the other
/// way round, so a sound never starts with the old one and goes on with the new. `edited`
/// are the files with edits; `others` the rest of the folder (those that gain an edit are
/// moved into `edited`). Prefetch media given already cut aren't copied anywhere. Returns
/// a note per place changed; the same sound edited differently in two places is an error.
pub fn link_streamed(edited: &mut Vec<(Manifest, Edits)>, others: Vec<Manifest>) -> std::result::Result<Vec<String>, String> {
    // Languages: a package names them; a loose bank or WEM is in a folder named after one.
    let languages: Vec<String> = edited
        .iter()
        .map(|(m, _)| m)
        .chain(&others)
        .flat_map(stream_places)
        .filter_map(|p| p.language)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let places = |m: &Manifest| {
        let folder = m.source.path.split('/').rev().skip(1).map(str::to_lowercase).find(|f| languages.contains(f));
        let mut places = stream_places(m);
        for p in places.iter_mut().filter(|p| p.language.is_none()) {
            p.language = folder.clone();
        }
        places
    };
    // Two places are the same sound if the IDs match and so do the languages, where known.
    let same = |a: &StreamPlace, b: &StreamPlace| a.sound == b.sound && (a.language.is_none() || b.language.is_none() || a.language == b.language);

    let mut sounds: Vec<(StreamPlace, Vec<u8>, String)> = Vec::new();
    for (m, edits) in edited.iter() {
        for p in places(m) {
            let Some(bytes) = edit_at(edits, &p).filter(|b| !(p.prefetch && is_cut(b))) else { continue };
            if let Some((_, _, from)) = sounds.iter().find(|(q, other, _)| same(q, &p) && other[..] != bytes[..]) {
                return Err(format!("sound {} is edited differently in {from} and {}; keep one", p.sound, m.source.path));
            }
            sounds.push((p, bytes.to_vec(), m.source.path.clone()));
        }
    }
    if sounds.is_empty() {
        return Ok(Vec::new());
    }
    let wanted = |m: &Manifest| places(m).iter().any(|p| sounds.iter().any(|(q, _, _)| same(q, p)));
    let others: Vec<Manifest> = others.into_iter().filter(|m| wanted(m)).collect();
    edited.extend(others.into_iter().map(|m| (m, Edits::new())));
    let mut notes = Vec::new();
    for (m, edits) in edited.iter_mut() {
        for p in places(m) {
            let Some((_, bytes, from)) = sounds.iter().find(|(q, _, _)| same(q, &p)) else { continue };
            if edit_at(edits, &p).is_some() {
                continue;
            }
            match p.track {
                Some(t) => match edits.entry(p.audio).or_insert_with(|| AudioEdit::Tracks(BTreeMap::new())) {
                    AudioEdit::Tracks(tracks) => {
                        tracks.insert(t, bytes.clone());
                    }
                    AudioEdit::File(_) => continue,
                },
                None if edits.contains_key(&p.audio) => continue,
                None => {
                    edits.insert(p.audio, AudioEdit::File(bytes.clone()));
                }
            }
            let what = if p.prefetch { "prefetch media" } else { "streamed sound" };
            notes.push(format!("{}: {what} {} given the new sound edited in {from}", m.source.path, p.sound));
        }
    }
    Ok(notes)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_names_use_forward_slashes_and_stay_inside() {
        assert_eq!(relative_name(&Path::new("a").join("b").join("c.pak")), "a/b/c.pak");
        assert_eq!(under(Path::new("out"), "a/b.pak"), Some(Path::new("out").join("a/b.pak")));
        assert_eq!(under(Path::new("out"), "../b.pak"), None);
        assert_eq!(under(Path::new("out"), "/etc/b.pak"), None);
        assert_eq!(under(Path::new("out"), "a/./b.pak"), Some(Path::new("out").join("a/./b.pak")));
    }
}
