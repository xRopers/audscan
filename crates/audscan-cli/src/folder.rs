//! `scan`, `extract` and `pack` given a folder: every file under it, one by one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use audscan_core::{
    AnyManifest, AudioEdit, Container, DirManifest, Edits, ExtractOptions, Manifest, Names, PackOptions, PackResult, ScanOptions, SourceInfo, extract_all, input,
    link_streamed, list_files, load_edits, pack, relative_name, scan, scan_dir, stream_places, under,
};

use audscan_core::formats::hirc::Hirc;
use audscan_core::names::bank_hircs;

use super::{ExtractJson, PackJson, ScanArgs, print_audio, print_conversions, print_json, print_naming_hint, print_plan, print_rejected};

/// What to show for a folder scan.
pub struct ScanShow {
    pub json: bool,
    pub each: bool,
    pub tracks: bool,
    pub show_rejected: bool,
}

pub fn scan_folder(root: &Path, output: Option<&Path>, filters: &ScanArgs, show: ScanShow, names: Names) -> Result<()> {
    let opts = filters.options();
    let mut found = scan_dir(root, &opts, &[])?;
    if !names.is_empty() {
        found.add_names(names);
    }
    if !show.json {
        for info in &found.info_files {
            println!("names from {}", relative_name(info));
        }
    }
    let manifest = found.manifest(root, opts);
    if let Some(path) = output {
        manifest.save(path)?;
    }
    let with_audio = || found.files.iter().filter(|f| !f.audio.is_empty() || !f.rejected.is_empty());
    let audio: usize = found.files.iter().map(|f| f.audio.len()).sum();
    if show.json {
        let files: Vec<_> = with_audio()
            .map(|f| serde_json::json!({ "path": relative_name(&f.path), "audio": f.manifest.audio, "rejected": f.rejected }))
            .collect();
        let errors: Vec<_> = found.errors.iter().map(|(p, e)| serde_json::json!({ "path": relative_name(p), "error": e.to_string() })).collect();
        print_json(&serde_json::json!({ "scanned": found.files.len(), "bytes": found.bytes, "files": files, "errors": errors }))?;
    } else {
        let mut rejected = 0;
        for f in with_audio() {
            rejected += f.rejected.len();
            if show.each {
                println!("== {} ({} audio file(s))", relative_name(&f.path), f.audio.len());
                print_audio(&f.audio, show.tracks);
                if show.show_rejected && !f.rejected.is_empty() {
                    print_rejected(&f.rejected);
                }
            } else if !f.audio.is_empty() {
                println!("{}: {}", relative_name(&f.path), summary(&f.manifest));
            }
        }
        let files = found.files.iter().filter(|f| !f.audio.is_empty()).count();
        println!("{audio} audio file(s) in {files} of {} files scanned ({} MB)", found.files.len(), found.bytes / 1_000_000);
        if rejected > 0 && !(show.each && show.show_rejected) {
            println!("{rejected} header(s) look like audio but can't be used (--each --show-rejected lists them)");
        }
        if let Some(path) = output {
            println!("manifest written to {}", path.display());
        }
    }
    for (path, e) in &found.errors {
        eprintln!("warning: {} not scanned: {e}", relative_name(path));
    }
    Ok(())
}

/// `3 bnk, 120 wem`: how many of each kind a file holds.
fn summary(m: &Manifest) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for a in &m.audio {
        *counts.entry(a.label()).or_default() += 1;
    }
    counts.iter().map(|(label, n)| format!("{n} {label}")).collect::<Vec<_>>().join(", ")
}

/// The manifest from `-m` for a folder, or a fresh scan of it.
/// A folder's manifest: from `path`, or scanning it now (adding `names`, if any).
fn folder_manifest(root: &Path, path: Option<&Path>, filters: &ScanArgs, skip: &[PathBuf], names: Option<Names>) -> Result<DirManifest> {
    match path {
        Some(path) => match AnyManifest::load(path)? {
            AnyManifest::Dir(m) => Ok(m),
            AnyManifest::File(_) => bail!("{} is a manifest of one file; a folder needs one from `audscan scan <folder> -o`", path.display()),
        },
        None => {
            let opts = filters.options();
            let mut found = scan_dir(root, &opts, skip)?;
            for (path, e) in &found.errors {
                eprintln!("warning: {} not scanned: {e}", relative_name(path));
            }
            if let Some(names) = names.filter(|n| !n.is_empty()) {
                found.add_names(names);
            }
            Ok(found.manifest(root, opts))
        }
    }
}

/// Where a file named in a folder manifest is, under `base`.
fn place(base: &Path, m: &Manifest) -> Result<PathBuf> {
    match under(base, &m.source.path) {
        Some(path) => Ok(path),
        None => bail!("the manifest names {:?}, which isn't a path inside the folder", m.source.path),
    }
}

pub fn extract_folder(
    root: &Path,
    manifest: Option<&Path>,
    dir: &Path,
    opts: &ExtractOptions,
    filters: &ScanArgs,
    names: Option<Names>,
    json: bool,
) -> Result<()> {
    let manifest = folder_manifest(root, manifest, filters, &[dir.to_path_buf()], names)?;
    if manifest.files.is_empty() {
        bail!("no audio to extract");
    }
    if opts.named && !json {
        print_naming_hint(&manifest.files);
    }
    let (mut rows, mut failed) = (Vec::new(), 0);
    let (mut audio, mut split, mut converted, mut not_converted) = (0, 0, 0, Vec::new());
    for m in &manifest.files {
        let result = (|| -> Result<_> {
            let data = input::open(&place(root, m)?)?;
            Ok(extract_all(&data, m, &place(dir, m)?, opts)?)
        })();
        match result {
            Ok(files) => {
                audio += files.len();
                split += files.iter().map(|f| f.split.len()).sum::<usize>();
                converted += files.iter().map(|f| f.converted.len()).sum::<usize>();
                if json {
                    rows.push(serde_json::json!({ "input": m.source.path, "files": files.iter().map(ExtractJson::from).collect::<Vec<_>>() }));
                } else {
                    println!("{}: {} audio file(s)", m.source.path, files.len());
                    for (path, note) in files.iter().flat_map(|f| &f.convert_notes) {
                        println!("  {}: {note}", path.display());
                    }
                }
                not_converted.extend(files.into_iter().flat_map(|f| f.not_converted));
            }
            Err(e) => {
                failed += 1;
                eprintln!("error: {}: {e:#}", m.source.path);
            }
        }
    }
    if json {
        print_json(&rows)?;
    } else {
        println!("{audio} audio file(s) from {} file(s) extracted to {}", manifest.files.len() - failed, dir.display());
        if opts.split {
            println!("{split} file(s) split out of banks and packages");
        }
        if opts.convert {
            print_conversions(not_converted.iter(), converted);
        }
    }
    if failed > 0 {
        bail!("{failed} file(s) couldn't be extracted");
    }
    Ok(())
}

/// The object hierarchies of every `.bnk` and `.pck` file under `root`.
fn loose_bank_hircs(root: &Path, skip: &[PathBuf]) -> Result<Vec<Hirc>> {
    let opts = ScanOptions { formats: vec![Container::Bnk, Container::Pck] };
    let mut hircs = Vec::new();
    for relative in list_files(root, skip)? {
        let ext = relative.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("bnk" | "pck")) {
            let data = input::open(&root.join(&relative))?;
            hircs.extend(bank_hircs(&data, &scan(&data, &opts).audio));
        }
    }
    Ok(hircs)
}

pub struct PackArgs<'a> {
    pub manifest: Option<&'a Path>,
    pub dir: &'a Path,
    pub output: Option<PathBuf>,
    pub dry_run: bool,
    pub force: bool,
    pub json: bool,
}

/// `game` -> `game.packed` next to it.
fn default_folder(root: &Path) -> PathBuf {
    let name = root.file_name().map_or_else(|| "output".into(), |n| n.to_string_lossy().into_owned());
    root.with_file_name(format!("{name}.packed"))
}

/// Pack every file under `root` that has an extract folder under `dir`; write those that
/// change to the same place under the output folder. Nothing is written unless every one
/// packs and verifies.
pub fn pack_folder(root: &Path, args: PackArgs, filters: &ScanArgs) -> Result<()> {
    let output = args.output.clone().unwrap_or_else(|| default_folder(root));
    if resolved(&output).starts_with(resolved(root)) {
        bail!("the output folder {} is inside the input folder; choose another --output", output.display());
    }
    // The files: from the manifest, or scanned now (those with a folder under `dir`; the
    // rest only if a streamed sound was edited, to find its other copies).
    let skip = [args.dir.to_path_buf(), output.clone()];
    let opts = filters.options();
    let has_folder = |m: &Manifest| place(args.dir, m).is_ok_and(|p| p.is_dir());
    let given = args.manifest.map(|_| folder_manifest(root, args.manifest, filters, &[], None)).transpose()?;
    let (with, mut rest): (Vec<Manifest>, Vec<Manifest>) = match &given {
        Some(dm) => dm.files.iter().cloned().partition(has_folder),
        None => {
            let mut found = Vec::new();
            for relative in list_files(root, &skip)? {
                if args.dir.join(&relative).is_dir() {
                    let data = input::open(&root.join(&relative))?;
                    let source = SourceInfo::describe(Path::new(&relative_name(&relative)), &data);
                    found.push(Manifest::new(source, opts.clone(), &scan(&data, &opts).audio));
                }
            }
            (found, Vec::new())
        }
    };
    let mut failed = Vec::new();
    let mut unedited: BTreeMap<String, usize> = BTreeMap::new();
    let mut edited: Vec<(Manifest, Edits)> = Vec::new();
    for m in with {
        let found = (|| -> Result<_> {
            let data = input::open(&place(root, &m)?)?;
            Ok(load_edits(&data, &m, &place(args.dir, &m)?)?)
        })();
        match found {
            Ok(found) => {
                unedited.insert(m.source.path.clone(), found.unchanged);
                edited.push((m, found.edits));
            }
            Err(e) => failed.push(format!("{}: {e:#}", m.source.path)),
        }
    }
    let streamed = edited.iter().any(|(m, edits)| {
        stream_places(m).iter().any(|p| match (edits.get(&p.audio), p.track) {
            (Some(AudioEdit::File(_)), None) => true,
            (Some(AudioEdit::Tracks(t)), Some(i)) => t.contains_key(&i),
            _ => false,
        })
    });
    if streamed && given.is_none() {
        eprintln!("a streamed sound was edited: looking through {} for its other copies", root.display());
        let found = scan_dir(root, &opts, &skip)?;
        rest = found.files.into_iter().map(|f| f.manifest).filter(|m| !m.audio.is_empty() && !unedited.contains_key(&m.source.path)).collect();
    }
    let linked = link_streamed(&mut edited, rest).unwrap_or_else(|e| {
        failed.push(e);
        Vec::new()
    });

    // Music tracks keep their clips' lengths: look for them in the folder's loose banks too
    // (each file's own are looked at by pack).
    let wwise = edited.iter().any(|(m, edits)| m.audio.iter().any(|a| edits.contains_key(&a.id) && (a.wwise || matches!(a.format, Container::Bnk | Container::Pck))));
    let banks = match wwise {
        true => Arc::new(loose_bank_hircs(root, &skip)?),
        false => Arc::default(),
    };
    let pack_opts = PackOptions { verify_source: !args.force, banks };
    let mut packed: Vec<(&Manifest, input::Input, PackResult, usize)> = Vec::new();
    for (m, edits) in &edited {
        let result = (|| -> Result<_> {
            let data = input::open(&place(root, m)?)?;
            let result = pack(&data, m, edits, &pack_opts)?;
            Ok((data, result))
        })();
        match result {
            Ok((data, result)) => packed.push((m, data, result, unedited.get(&m.source.path).copied().unwrap_or(0))),
            Err(e) => failed.push(format!("{}: {e:#}", m.source.path)),
        }
    }
    let changed: Vec<_> = packed.iter().filter(|(_, _, r, _)| r.changed() > 0).collect();
    let write = !args.dry_run && failed.is_empty() && !changed.is_empty();
    if write {
        for (m, data, result, _) in &changed {
            let path = place(&output, m)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| anyhow::anyhow!("{}: {e}", parent.display()))?;
            }
            result.write_file(data, &path)?;
        }
    }
    if args.json {
        let files: Vec<_> = packed
            .iter()
            .map(|(m, _, r, unchanged)| {
                serde_json::json!({
                    "input": m.source.path,
                    "audio": r.audio.iter().map(PackJson::from).collect::<Vec<_>>(),
                    "fields": r.fields.iter().map(|f| serde_json::json!({ "offset": f.offset, "big_endian": f.big_endian, "old": f.old, "new": f.new, "measures": f.measures })).collect::<Vec<_>>(),
                    "input_size": r.input_len,
                    "output_size": r.output_len,
                    "unedited_files": unchanged,
                    "output": (write && r.changed() > 0).then(|| place(&output, m).ok().map(|p| p.display().to_string())).flatten(),
                })
            })
            .collect();
        print_json(&serde_json::json!({ "files": files, "linked": linked, "errors": failed }))?;
    } else {
        for note in &linked {
            println!("linked: {note}");
        }
        let quiet = packed.iter().filter(|(_, _, r, _)| r.audio.is_empty()).count();
        for (m, _, r, unchanged) in packed.iter().filter(|(_, _, r, _)| !r.audio.is_empty()) {
            println!("== {} ({} changed, {unchanged} unedited file(s))", m.source.path, r.changed());
            for plan in &r.audio {
                print_plan(plan, m);
            }
            for f in &r.fields {
                let order = if f.big_endian { "BE" } else { "LE" };
                println!("size field at {:#x} ({order}): {} -> {} (it measures {})", f.offset, f.old, f.new, f.measures);
            }
        }
        if quiet > 0 {
            println!("{quiet} other file(s) have an extract folder but no edits");
        }
        for e in &failed {
            eprintln!("error: {e}");
        }
        match (changed.len(), args.dry_run) {
            _ if !failed.is_empty() => {}
            (0, _) => println!("nothing to pack: no edited audio in {}", args.dir.display()),
            (n, true) => println!("dry run: {n} file(s) would change; nothing written"),
            (n, false) => println!("{n} file(s) packed into {} (verified)", output.display()),
        }
    }
    if !failed.is_empty() {
        bail!("{} file(s) couldn't be packed, so nothing was written", failed.len());
    }
    Ok(())
}

/// `path` made absolute with links and `..` resolved, as far as it exists.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            return rest.iter().rev().fold(real, |p, name| p.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            }
            _ => return path.to_path_buf(),
        }
    }
}
