//! Where `convert` and `encode` write each file, settled before anything is written so
//! that no two inputs end up in one output.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};

/// One input and its output path, which still has the input's extension.
#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    pub input: PathBuf,
    pub output: PathBuf,
}

/// The output of each input: beside it, or in `dir`. Inputs of the same name keep as much
/// of their folders under `dir` as tells them apart (`sfx/1.wem` and `english/1.wem` go to
/// `dir/sfx/1` and `dir/english/1`). Names are compared without their extension, as the
/// output's isn't known until a file is read. A file given twice is done once; two files
/// that would still share an output are an error.
pub fn plan(files: Vec<PathBuf>, dir: Option<&Path>) -> Result<Vec<Job>> {
    // Each input with its full folder.
    let mut inputs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut seen = HashSet::new();
    for f in files {
        let folder = full_folder(&f);
        if seen.insert(folder.join(f.file_name().unwrap_or_default())) {
            inputs.push((f, folder));
        }
    }

    let mut same_name: BTreeMap<OsString, Vec<usize>> = BTreeMap::new();
    for (i, (f, _)) in inputs.iter().enumerate() {
        same_name.entry(fold(f.file_stem().unwrap_or_default().as_ref())).or_default().push(i);
    }
    let mut outputs: Vec<PathBuf> = inputs.iter().map(|(f, _)| dir.map_or_else(|| f.clone(), |d| d.join(f.file_name().unwrap_or_default()))).collect();
    for group in same_name.values().filter(|g| g.len() > 1) {
        if let Some(d) = dir {
            let folders: Vec<Vec<Component>> = group.iter().map(|&i| inputs[i].1.components().filter(|c| matches!(c, Component::Normal(_))).collect()).collect();
            let shared = (0..folders[0].len()).take_while(|&n| folders.iter().all(|f| f.get(n) == Some(&folders[0][n]))).count();
            for (&i, folder) in group.iter().zip(&folders) {
                outputs[i] = d.join(folder[shared..].iter().collect::<PathBuf>()).join(inputs[i].0.file_name().unwrap_or_default());
            }
        }
        let mut taken: BTreeMap<OsString, usize> = BTreeMap::new();
        for &i in group {
            // Beside the inputs, compare full folders: `a/1.wav` and `./a/1.opus` are one.
            let folder = if dir.is_some() { outputs[i].parent().unwrap_or(Path::new("")) } else { &inputs[i].1 };
            if let Some(other) = taken.insert(fold(&folder.join(outputs[i].file_stem().unwrap_or_default())), i) {
                bail!("{} and {} would be written to the same file; do them separately", inputs[other].0.display(), inputs[i].0.display());
            }
        }
    }
    Ok(inputs.into_iter().zip(outputs).map(|((input, _), output)| Job { input, output }).collect())
}

/// The folder a file is in, in full.
fn full_folder(file: &Path) -> PathBuf {
    let parent = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // A folder that isn't there fails when the file is read.
    parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf())
}

/// A path as its file system compares it: Windows and macOS ignore case.
fn fold(path: &Path) -> OsString {
    if cfg!(any(windows, target_os = "macos")) { path.to_string_lossy().to_lowercase().into() } else { path.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outputs(files: &[&str], dir: Option<&str>) -> Vec<PathBuf> {
        plan(files.iter().map(PathBuf::from).collect(), dir.map(Path::new)).unwrap().into_iter().map(|j| j.output).collect()
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn only_clashing_names_keep_their_folders() {
        assert_eq!(outputs(&["a/1.wem", "b/2.wem"], Some("out")), paths(&["out/1.wem", "out/2.wem"]));
        assert_eq!(outputs(&["x/a/1.wem", "x/b/1.wem", "x/b/2.wem"], Some("out")), paths(&["out/a/1.wem", "out/b/1.wem", "out/2.wem"]));
        // Folders that differ above a shared name, and one inside the other.
        assert_eq!(outputs(&["a/sfx/1.wem", "b/sfx/1.wem"], Some("out")), paths(&["out/a/sfx/1.wem", "out/b/sfx/1.wem"]));
        assert_eq!(outputs(&["a/1.wem", "a/b/1.wem"], Some("out")), paths(&["out/1.wem", "out/b/1.wem"]));
        // `..` never leads out of the output folder.
        assert_eq!(outputs(&["../no/1.wem", "nope/1.wem"], Some("out")), paths(&["out/no/1.wem", "out/nope/1.wem"]));
        // Beside the inputs nothing changes.
        assert_eq!(outputs(&["a/1.wem", "b/1.wem"], None), paths(&["a/1.wem", "b/1.wem"]));
    }

    #[test]
    fn a_file_given_twice_is_done_once_and_a_shared_output_is_an_error() {
        assert_eq!(outputs(&["a/1.wem", "a/1.wem"], Some("out")), paths(&["out/1.wem"]));
        for dir in [None, Some(Path::new("out"))] {
            let e = plan(paths(&["a/1.wav", "a/1.opus"]), dir).unwrap_err().to_string();
            assert!(e.contains("1.wav") && e.contains("1.opus"), "{e}");
        }
    }
}
