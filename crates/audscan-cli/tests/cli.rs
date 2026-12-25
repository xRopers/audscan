//! Run the real binary on the fixtures.

use std::fs;
use std::process::Command;

use serde_json::Value;

fn audscan() -> Command {
    Command::new(env!("CARGO_BIN_EXE_audscan"))
}

fn write_fixture(dir: &std::path::Path, f: &audscan_fixtures::Fixture) -> std::path::PathBuf {
    let path = dir.join(format!("{}.bin", f.name));
    fs::write(&path, &f.data).unwrap();
    path
}

#[test]
fn scan_json_lists_audio_and_rejected_headers() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let out = audscan().args(["scan", "--json"]).arg(&input).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let audio = json["audio"].as_array().unwrap();
    let offsets: Vec<_> = audio.iter().map(|a| a["offset"].as_u64().unwrap()).collect();
    let expected: Vec<_> = f.expected.iter().map(|e| e.offset as u64).collect();
    assert_eq!(offsets, expected);
    assert_eq!(json["rejected"].as_array().unwrap().len(), f.rejected.len());
    assert_eq!(audio[1]["codec"], "Wwise Vorbis");
    assert_eq!(audio[1]["big_endian"], true);
    assert_eq!(audio[1]["file"], format!("{:08x}.wem", f.expected[1].offset));
    let bank = audio.iter().find(|a| a["format"] == "fsb5").unwrap();
    assert_eq!(bank["tracks"][1]["name"], "vo_line_01");
}

#[test]
fn scan_text_then_extract_with_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let manifest = dir.path().join("m.json");
    let out = audscan().arg("scan").arg(&input).arg("-o").arg(&manifest).args(["--show-rejected", "--tracks"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(&format!("{} audio file(s) found", f.expected.len())), "{text}");
    assert!(text.contains("unknown codec 99"), "{text}");
    assert!(text.contains("3 tracks: music_intro, vo_line_01, amb_odd"), "{text}");
    assert!(text.contains("wem BE"), "{text}");
    // 441000 samples at 44.1 kHz.
    assert!(text.contains("0:10.000  music_intro"), "{text}");

    let out_dir = dir.path().join("out");
    let out = audscan().arg("extract").arg(&input).arg("-m").arg(&manifest).arg("-d").arg(&out_dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let extensions = ["wav", "wem", "fsb", "ogg", "bnk", "pck"];
    for e in &f.expected {
        let found: Vec<_> = extensions.iter().map(|x| out_dir.join(format!("{:08x}.{x}", e.offset))).filter(|p| p.exists()).collect();
        assert_eq!(found.len(), 1, "{:#x}", e.offset);
        assert_eq!(fs::read(&found[0]).unwrap(), &f.data[e.offset..e.offset + e.size]);
    }
}

#[test]
fn extract_refuses_a_changed_input_unless_forced() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let manifest = dir.path().join("m.json");
    assert!(audscan().arg("scan").arg(&input).arg("-o").arg(&manifest).output().unwrap().status.success());
    // Change a byte outside every file.
    let mut data = f.data.clone();
    data[10] ^= 0xff;
    fs::write(&input, &data).unwrap();
    let out_dir = dir.path().join("out");
    let run = |force: bool| {
        let mut cmd = audscan();
        cmd.arg("extract").arg(&input).arg("-m").arg(&manifest).arg("-d").arg(&out_dir);
        if force {
            cmd.arg("--force");
        }
        cmd.output().unwrap()
    };
    let out = run(false);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not match the manifest"));
    assert!(run(true).status.success());
}

#[test]
fn formats_filter_takes_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let out = audscan().args(["scan", "--json", "--formats", "wem,fmod"]).arg(&input).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let formats: Vec<_> = json["audio"].as_array().unwrap().iter().map(|a| a["format"].as_str().unwrap().to_string()).collect();
    // wem is RIFF; fmod is FSB4 and FSB5.
    assert!(formats.iter().all(|f| f == "riff" || f == "fsb4" || f == "fsb5"), "{formats:?}");
    assert!(formats.contains(&"fsb4".to_string()) && formats.contains(&"fsb5".to_string()));
}

#[test]
fn extract_split_writes_wwise_files_and_lists_them() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let out_dir = dir.path().join("out");
    let out = audscan().arg("extract").arg(&input).arg("-d").arg(&out_dir).arg("--split").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // 3 + 3 + 1 from the FSB4 banks, 3 + 1 + 3 from the FSB5 ones, 3 + 1 from the Wwise
    // banks, 4 + 1 from the packages.
    assert!(String::from_utf8_lossy(&out.stdout).contains("23 file(s) split out"), "{}", String::from_utf8_lossy(&out.stdout));
    let pck = f.expected.iter().find(|e| e.container == "pck").unwrap();
    assert!(out_dir.join(format!("{:08x}", pck.offset)).join("english(us)").join("100.wem").exists());

    let out = audscan().args(["scan", "--tracks"]).arg(&input).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("4 files (1 bnk, 3 wem): 777, 100, 100, ..."), "{text}");
    assert!(text.contains("100 [english(us)]"), "{text}");
    assert!(text.contains("bnk BE"), "{text}");
}

#[test]
fn convert_writes_ogg_and_wav_and_reports_what_it_cant() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = audscan_fixtures::Rng::new(11);
    let vorbis = dir.path().join("music.wem");
    fs::write(&vorbis, audscan_fixtures::wwise_vorbis_wem(2, 500, 0, &[0, 1, 1, 0], &mut rng)).unwrap();
    let ima = dir.path().join("step.wem");
    fs::write(&ima, audscan_fixtures::wwise_ima_wem(1, 2, &mut rng)).unwrap();
    let out = audscan().arg("convert").arg(&vorbis).arg(&ima).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(dir.path().join("music.ogg").exists() && dir.path().join("step.wav").exists());
    assert!(String::from_utf8_lossy(&out.stdout).contains("2 converted, 0 not"));

    // Into another folder, as JSON, with one that can't be converted: the rest still are.
    let cut = dir.path().join("cut.wem");
    let whole = audscan_fixtures::wwise_vorbis_wem(2, 500, 0, &[0, 1, 1, 0], &mut rng);
    fs::write(&cut, &whole[..whole.len() - 10]).unwrap();
    let out_dir = dir.path().join("out");
    let out = audscan().args(["convert", "--json", "-d"]).arg(&out_dir).arg(&vorbis).arg(&cut).output().unwrap();
    assert!(!out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json[0]["codec"], "Wwise Vorbis");
    assert!(json[1]["error"].as_str().unwrap().contains("bytes are here"));
    assert!(out_dir.join("music.ogg").exists());
}

#[test]
fn encode_makes_wems_from_wavs_like_the_one_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = audscan_fixtures::Rng::new(13);
    let wav = dir.path().join("voice.wav");
    fs::write(&wav, audscan_fixtures::pcm_wav(1, 48000, 24, 100, &mut rng)).unwrap();
    let like = dir.path().join("old.wem");
    fs::write(&like, audscan_fixtures::wwise_pcm_wem(1, 50, &mut rng)).unwrap(); // 44100 Hz
    let out = audscan().arg("encode").arg(&wav).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("made 16-bit from PCM 24-bit") && text.contains("1 made, 0 not"), "{text}");
    let scan = audscan().args(["scan", "--json"]).arg(dir.path().join("voice.wem")).output().unwrap();
    let json: Value = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!((json["audio"][0]["codec"].as_str(), json["audio"][0]["wwise"].as_bool()), (Some("PCM 16-bit"), Some(true)));

    // Not at the rate of the WEM it's to replace.
    let out = audscan().args(["encode", "--json", "--like"]).arg(&like).arg(&wav).output().unwrap();
    assert!(!out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json[0]["error"].as_str().unwrap().contains("resample"), "{json}");

    // Ogg Opus becomes a Wwise Opus WEM.
    let opus = dir.path().join("music.opus");
    fs::write(&opus, ogg_opus(&mut rng)).unwrap();
    let out = audscan().args(["encode", "--json"]).arg(&opus).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json[0]["codec"], "Wwise Opus");
    let scan = audscan().args(["scan", "--json"]).arg(dir.path().join("music.wem")).output().unwrap();
    let json: Value = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!(json["audio"][0]["codec"], "Wwise Opus (WEM)");
}

/// An Ogg Opus file: a fixture Wwise Opus WEM converted by `audscan convert`.
fn ogg_opus(rng: &mut audscan_fixtures::Rng) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let wem = dir.path().join("x.wem");
    fs::write(&wem, audscan_fixtures::wwise_opus_wem(2, 12, 11000, 312, rng)).unwrap();
    assert!(audscan().arg("convert").arg(&wem).output().unwrap().status.success());
    fs::read(dir.path().join("x.ogg")).unwrap()
}

#[test]
fn extract_convert_turns_wems_into_ogg() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = audscan_fixtures::Rng::new(12);
    let mut data = rng.bytes(64);
    data.extend(audscan_fixtures::wwise_vorbis_wem(1, 300, 0, &[0, 0, 1], &mut rng));
    let input = dir.path().join("game.pak");
    fs::write(&input, &data).unwrap();
    let out_dir = dir.path().join("out");
    let out = audscan().arg("extract").arg(&input).arg("-d").arg(&out_dir).arg("--convert").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 WEM(s) converted to Ogg/WAV"));
    assert!(out_dir.join("00000040.wem").exists() && out_dir.join("00000040.ogg").exists());
}

#[test]
fn pack_puts_edited_files_and_tracks_back() {
    let dir = tempfile::tempdir().unwrap();
    let f = audscan_fixtures::audio_archive();
    let input = write_fixture(dir.path(), &f);
    let out_dir = dir.path().join("out");
    assert!(audscan().arg("extract").arg(&input).arg("-d").arg(&out_dir).arg("--split").output().unwrap().status.success());

    // Nothing edited yet.
    let out = audscan().arg("pack").arg(&input).arg("-d").arg(&out_dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("nothing to pack"));

    // A smaller PCM WEM for the loose one, and a new WAV for the v0 FSB5 bank's track.
    let mut rng = audscan_fixtures::Rng::new(42);
    let wem_at = f.expected[3].offset;
    fs::write(out_dir.join(format!("{wem_at:08x}.wem")), audscan_fixtures::pcm_wem(1, 48000, 100, &mut rng)).unwrap();
    let fsb_at = f.expected.iter().find(|e| e.label == "fsb5" && e.codec == "PCM 16-bit").unwrap().offset;
    let wav = audscan_fixtures::pcm_wav(1, 22050, 16, 250, &mut rng);
    fs::write(out_dir.join(format!("{fsb_at:08x}")).join("track0.wav"), &wav).unwrap();

    let packed = dir.path().join("packed.bin");
    let out = audscan().arg("pack").arg(&input).arg("-d").arg(&out_dir).arg("-o").arg(&packed).arg("--dry-run").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("dry run: 2 file(s) would change"), "{text}");
    assert!(text.contains("padded inside"), "{text}");
    assert!(!packed.exists());

    let out = audscan().args(["pack", "--json"]).arg(&input).arg("-d").arg(&out_dir).arg("-o").arg(&packed).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let audio = json["audio"].as_array().unwrap();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0]["outcome"], "replaced");
    assert_eq!(audio[1]["outcome"], "tracks_replaced");
    assert_eq!(audio[1]["tracks"][0], 0);
    assert_eq!(json["output_size"], json["input_size"]);

    // The packed file scans to the same files, with the new track in the bank.
    let out = audscan().args(["scan", "--json"]).arg(&packed).output().unwrap();
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let audio = json["audio"].as_array().unwrap();
    assert_eq!(audio.len(), f.expected.len());
    let bank = audio.iter().find(|a| a["offset"] == fsb_at as u64).unwrap();
    assert_eq!(bank["tracks"][0]["samples"], 250);
    assert_eq!(bank["tracks"][0]["sample_rate"], 22050);

    // Refuses to overwrite the input.
    let out = audscan().arg("pack").arg(&input).arg("-d").arg(&out_dir).arg("-o").arg(&input).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("overwrite the input"));
}

#[test]
fn a_folder_is_scanned_extracted_and_packed_file_by_file() {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("game");
    fs::create_dir_all(game.join("sounds").join("vo")).unwrap();
    let mut rng = audscan_fixtures::Rng::new(7);
    let wem = audscan_fixtures::pcm_wem(1, 48000, 300, &mut rng);
    let (bank, _) = audscan_fixtures::bnk(false, 0x88, &[(11, wem.clone()), (12, audscan_fixtures::pcm_wem(1, 48000, 200, &mut rng))], &mut rng);
    fs::write(game.join("sounds").join("vo").join("lines.bnk"), &bank).unwrap();
    fs::write(game.join("sounds").join("one.wem"), &wem).unwrap();
    fs::write(game.join("readme.txt"), b"no audio here").unwrap();

    // Scan: one line per file with audio, and a folder manifest.
    let manifest = dir.path().join("m.json");
    let out = audscan().arg("scan").arg(&game).arg("-o").arg(&manifest).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("sounds/one.wem: 1 wem"), "{text}");
    assert!(text.contains("sounds/vo/lines.bnk: 1 bnk"), "{text}");
    assert!(text.contains("2 audio file(s) in 2 of 3 files scanned"), "{text}");
    let m: Value = serde_json::from_str(&fs::read_to_string(&manifest).unwrap()).unwrap();
    assert_eq!(m["version"], 2);
    assert_eq!(m["scanned"], 3);
    let paths: Vec<_> = m["files"].as_array().unwrap().iter().map(|f| f["source"]["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["sounds/one.wem", "sounds/vo/lines.bnk"]);
    let out = audscan().args(["scan", "--each", "--tracks"]).arg(&game).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("== sounds/vo/lines.bnk (1 audio file(s))"));

    // Extract: each file's audio under its own path; the folder manifest works with -m.
    let x = dir.path().join("x");
    let out = audscan().arg("extract").arg(&game).arg("-m").arg(&manifest).arg("-d").arg(&x).arg("--split").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let split = x.join("sounds").join("vo").join("lines.bnk").join("00000000").join("11.wem");
    assert_eq!(fs::read(&split).unwrap(), wem);
    assert!(x.join("sounds").join("one.wem").join("00000000.wem").exists());

    // Pack: only the changed file is written, at its place under the output folder.
    let new = audscan_fixtures::pcm_wem(1, 48000, 900, &mut rng);
    fs::write(&split, &new).unwrap();
    let packed = dir.path().join("mod");
    let out = audscan().arg("pack").arg(&game).arg("-d").arg(&x).arg("-o").arg(&packed).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}{text}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("== sounds/vo/lines.bnk (1 changed"), "{text}");
    assert!(text.contains("1 other file(s) have an extract folder but no edits"), "{text}");
    assert!(text.contains("1 file(s) packed into"), "{text}");
    let written: Vec<_> = walk(&packed);
    assert_eq!(written, [packed.join("sounds").join("vo").join("lines.bnk")]);
    let out = audscan().args(["extract", "--split"]).arg(&written[0]).arg("-d").arg(dir.path().join("check")).output().unwrap();
    assert!(out.status.success());
    assert_eq!(fs::read(dir.path().join("check").join("00000000").join("11.wem")).unwrap(), new);

    // The same with the folder manifest; a one-file manifest, or an output inside the
    // input, is refused.
    let again = dir.path().join("mod2");
    let out = audscan().arg("pack").arg(&game).arg("-m").arg(&manifest).arg("-d").arg(&x).arg("-o").arg(&again).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read(again.join("sounds").join("vo").join("lines.bnk")).unwrap(), fs::read(&written[0]).unwrap());
    let one = dir.path().join("one.json");
    assert!(audscan().arg("scan").arg(game.join("sounds").join("one.wem")).arg("-o").arg(&one).output().unwrap().status.success());
    let out = audscan().arg("extract").arg(&game).arg("-m").arg(&one).arg("-d").arg(&x).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("is a manifest of one file"));
    let out = audscan().arg("extract").arg(game.join("sounds").join("one.wem")).arg("-m").arg(&manifest).arg("-d").arg(&x).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("is a folder's manifest"));
    let out = audscan().arg("pack").arg(&game).arg("-d").arg(&x).arg("-o").arg(game.join("out")).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("inside the input folder"));
}

/// Every file under `dir`, sorted.
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { out.extend(walk(&path)) } else { out.push(path) }
    }
    out.sort();
    out
}

/// https://github.com/xRopers/audscan/issues/1
#[test]
fn convert_and_encode_keep_files_of_the_same_name_apart() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = audscan_fixtures::Rng::new(9);
    let folders = ["sfx", "english(us)"];
    for (folder, frames) in folders.iter().zip([800, 1600]) {
        fs::create_dir(dir.path().join(folder)).unwrap();
        fs::write(dir.path().join(folder).join("100.wem"), audscan_fixtures::wwise_pcm_wem(1, frames, &mut rng)).unwrap();
    }
    let run = |args: &[&str]| audscan().current_dir(dir.path()).args(args).output().unwrap();
    let read = |path: String| fs::read(dir.path().join(path)).unwrap();

    // Each alone, for what it should give; then both at once, twice (a rerun replaces).
    for folder in folders {
        assert!(run(&["convert", &format!("{folder}/100.wem")]).status.success());
    }
    for _ in 0..2 {
        let out = run(&["convert", "-d", "out", "sfx/100.wem", "english(us)/100.wem"]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        for folder in folders {
            assert_eq!(read(format!("out/{folder}/100.wav")), read(format!("{folder}/100.wav")));
        }
    }
    assert_ne!(read("out/sfx/100.wav".into()), read("out/english(us)/100.wav".into()));

    assert!(run(&["encode", "-d", "wems", "sfx/100.wav", "english(us)/100.wav"]).status.success());
    assert_ne!(read("wems/sfx/100.wem".into()), read("wems/english(us)/100.wem".into()));

    // Two files that make one WEM: refused before anything is written.
    fs::copy(dir.path().join("sfx/100.wav"), dir.path().join("sfx/100.opus")).unwrap();
    let before = read("sfx/100.wem".into());
    let out = run(&["encode", "sfx/100.wav", "sfx/100.opus"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("same file"));
    assert_eq!(read("sfx/100.wem".into()), before);
}
