//! The window itself, driven with egui_kittest (no GPU): clicks go through the real
//! widgets and are checked through the accessibility tree. Nothing here plays sound.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use audscan_gui::App;
use audscan_gui::app::Action;
use audscan_gui::session::Selection;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

fn harness() -> Harness<'static, App> {
    Harness::builder().with_size([1400.0, 900.0]).build_ui_state(|ui, app: &mut App| app.show(ui), App::new())
}

/// Finish the running job (if any) and let the window catch up.
fn settle(h: &mut Harness<'static, App>) {
    let app = h.state_mut();
    app.jobs.wait(&mut app.session);
    h.run_steps(3);
}

/// Step until `done` holds (previews decode on another thread).
fn wait_until(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(h.state()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
        h.step();
    }
}

struct Input {
    _dir: tempfile::TempDir,
    path: PathBuf,
    fixture: audscan_fixtures::Fixture,
}

fn input() -> Input {
    let fixture = audscan_fixtures::audio_archive();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.bin");
    std::fs::write(&path, &fixture.data).unwrap();
    Input { _dir: dir, path, fixture }
}

fn open(h: &mut Harness<'static, App>, input: &Input) {
    h.state_mut().request(Action::OpenFile(input.path.clone()));
    settle(h);
}

fn offset_label(offset: usize) -> String {
    format!("{offset:#010x}")
}

#[test]
fn welcome_screen() {
    let mut h = harness();
    h.run_steps(2);
    h.get_by_label("Open a file…");
    h.get_by_label("or drop a file on this window");
}

#[test]
fn open_lists_everything_found() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let n = input.fixture.expected.len();
    assert_eq!(h.state().session.audio().len(), n);
    h.get_by_label(&format!("{n} audio files"));
    h.get_by_label(&format!("{} rejected", input.fixture.rejected.len()));
    h.get_by_label("3 tracks: music_intro, vo_line_01, amb_odd");
    h.get_by_label("wem BE");
}

#[test]
fn click_a_wav_to_decode_its_waveform() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let first = &input.fixture.expected[0];
    h.get_by_label(&offset_label(first.offset)).click();
    h.run_steps(2);
    assert_eq!(h.state().selected, Some(Selection { id: 0, track: None }));
    wait_until(&mut h, "the preview", |app| app.shown().is_some());
    let preview = h.state().shown().unwrap().as_ref().unwrap().clone();
    assert_eq!((preview.pcm.channels, preview.pcm.sample_rate, preview.pcm.frames()), (2, 44100, 1000));
    h.run_steps(2);
    h.get_by_label("waveform");
    h.get_by_label("Play");
}

#[test]
fn a_bank_lists_its_tracks_and_a_track_can_be_picked() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let bank = input.fixture.expected.iter().position(|e| e.container == "fsb4" && e.codec == "mixed").unwrap();
    h.get_by_label(&offset_label(input.fixture.expected[bank].offset)).click();
    h.run_steps(2);
    h.get_by_label("3 tracks");
    h.get_by_label("Pick a track to play it.");
    // A PCM track splits out as a WAV and plays; MPEG isn't decoded.
    h.get_by_label("menu_theme").click();
    h.run_steps(2);
    assert_eq!(h.state().selected, Some(Selection { id: bank as u32, track: Some(0) }));
    wait_until(&mut h, "the track's preview", |app| app.shown().is_some());
    let preview = h.state().shown().unwrap().as_ref().unwrap().clone();
    assert_eq!((preview.pcm.channels, preview.pcm.frames()), (2, 250));
    h.get_by_label("voice_01").click();
    h.run_steps(2);
    wait_until(&mut h, "the MPEG track's preview", |app| app.shown().is_some());
    assert!(h.state().shown().unwrap().is_err());
    h.run_steps(2);
    assert!(h.query_by_label_contains("Can't play this").is_some());
}

#[test]
fn arrow_keys_move_through_files() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().selected.map(|s| s.id), Some(0));
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().selected.map(|s| s.id), Some(1));
}

#[test]
fn filter_narrows_the_table() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    h.state_mut().filter = "opus".into();
    h.run_steps(3);
    let opus = input.fixture.expected.iter().find(|e| e.codec == "Opus").unwrap();
    h.get_by_label(&offset_label(opus.offset));
    assert!(h.query_by_label(&offset_label(input.fixture.expected[0].offset)).is_none());
}

#[test]
fn extract_all_split_and_converted() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let dir = tempfile::tempdir().unwrap();
    h.state_mut().extract_to(dir.path().to_path_buf(), None, true, true);
    settle(&mut h);
    let last = h.state().session.log.last().unwrap().text.clone();
    assert!(last.starts_with(&format!("extracted {} file(s)", input.fixture.expected.len())), "{last}");
    let bank = input.fixture.expected.iter().find(|e| e.container == "fsb4" && e.codec == "mixed").unwrap();
    assert!(dir.path().join(format!("{:08x}", bank.offset)).join("menu_theme.wav").exists());
}

#[test]
fn replace_a_track_preview_it_and_pack() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let bank = input.fixture.expected.iter().position(|e| e.label == "fsb5" && e.codec == "PCM 16-bit").unwrap() as u32;
    let track = Selection { id: bank, track: Some(0) };
    h.state_mut().select(track);
    h.run_steps(2);

    // A shorter WAV for the bank's one PCM track: checked, then taken.
    let mut rng = audscan_fixtures::Rng::new(5);
    let wav = input.path.with_file_name("new.wav");
    std::fs::write(&wav, audscan_fixtures::pcm_wav(1, 22050, 16, 250, &mut rng)).unwrap();
    h.state_mut().replace_with(track, wav.clone());
    settle(&mut h);
    assert_eq!(h.state().session.edit_path(track), Some(&wav));
    assert!(h.state().session.log.iter().any(|l| l.text.contains("smaller: padded inside")), "{:?}", h.state().session.log.last());
    h.run_steps(2);
    assert!(!h.get_all_by_label("edited").collect::<Vec<_>>().is_empty());

    // The preview plays the replacement, or the original when asked.
    wait_until(&mut h, "the replacement's preview", |app| app.shown().is_some());
    assert_eq!(h.state().shown().unwrap().as_ref().unwrap().pcm.frames(), 250);
    h.get_by_label("the original").click();
    h.run_steps(2);
    wait_until(&mut h, "the original's preview", |app| app.shown().is_some());
    assert_eq!(h.state().shown().unwrap().as_ref().unwrap().pcm.frames(), 500);

    // Something that can't go in is refused, and the edit stays.
    let wem = input.path.with_file_name("new.wem");
    std::fs::write(&wem, audscan_fixtures::pcm_wem(1, 22050, 10, &mut rng)).unwrap();
    h.state_mut().replace_with(track, wem);
    settle(&mut h);
    assert!(h.state().session.log.last().unwrap().text.starts_with("Replace:"));
    assert_eq!(h.state().session.edit_path(track), Some(&wav));

    // Dry run from the pack window, then write.
    h.get_by_label("Pack 1 edited…").click();
    h.run_steps(2);
    h.get_by_label("Dry run").click();
    h.run_steps(1);
    settle(&mut h);
    assert_eq!(h.state().session.last_pack.as_ref().unwrap().changed(), 1);
    h.get_by_label("Dry run: 1 file(s) would change.");
    let out = input.path.with_file_name("packed.bin");
    h.state_mut().start_pack(Some(out.clone()));
    settle(&mut h);
    let packed = std::fs::read(&out).unwrap();
    assert_eq!(packed.len(), input.fixture.data.len());
    let found = audscan_core::scan(&packed, &audscan_core::ScanOptions::default()).audio;
    let now = found.iter().find(|a| a.offset == input.fixture.expected[bank as usize].offset as u64).unwrap();
    assert_eq!(now.info.tracks[0].samples, Some(250));
    h.get_by_label_contains("Written and verified");
}

#[test]
fn a_wav_replaces_a_wem_track_as_a_pcm_wem() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let manifest = h.state().session.scanned.as_ref().unwrap().manifest.clone();
    let (id, t, track) = manifest
        .audio
        .iter()
        .filter(|a| a.format == audscan_core::Container::Bnk)
        .find_map(|a| a.tracks.iter().enumerate().find(|(_, t)| t.codec.as_deref() == Some("PCM 16-bit") && t.note.is_none()).map(|(i, t)| (a.id, i, t.clone())))
        .expect("a bank with a whole PCM WEM");
    let selection = Selection { id, track: Some(t) };
    let mut rng = audscan_fixtures::Rng::new(6);
    let wav = input.path.with_file_name("line.wav");
    std::fs::write(&wav, audscan_fixtures::pcm_wav(track.channels, track.sample_rate, 16, 20, &mut rng)).unwrap();
    h.state_mut().replace_with(selection, wav.clone());
    settle(&mut h);
    assert_eq!(h.state().session.edit_path(selection), Some(&wav));
    assert!(h.state().session.log.iter().any(|l| l.text.contains("made a Wwise PCM WEM from the WAV")), "{:?}", h.state().session.log);
}

#[test]
fn unpacked_edits_are_confirmed_before_they_are_dropped() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let out_dir = input.path.with_file_name("out");
    h.state_mut().extract_to(out_dir.clone(), None, true, false);
    settle(&mut h);
    // Edit the loose PCM WEM in the extract folder, then import.
    let mut rng = audscan_fixtures::Rng::new(6);
    let wem = &input.fixture.expected[3];
    std::fs::write(out_dir.join(format!("{:08x}.wem", wem.offset)), audscan_fixtures::pcm_wem(1, 48000, 20, &mut rng)).unwrap();
    h.state_mut().import_edits_from(out_dir);
    settle(&mut h);
    assert_eq!(h.state().session.edits.len(), 1);

    h.state_mut().request(Action::Close);
    h.run_steps(2);
    h.get_by_label("Unpacked edits");
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(h.state().confirm.is_none());
    assert!(h.state().session.file.is_some());
    h.state_mut().request(Action::Close);
    h.run_steps(2);
    h.get_by_label("Discard edits").click();
    h.run_steps(2);
    assert!(h.state().session.file.is_none());
    assert!(h.state().session.edits.is_empty());
}

#[test]
fn wwise_names_beside_the_file_name_its_tracks_and_the_filter_finds_them() {
    let input = input();
    let mut h = harness();
    open(&mut h, &input);
    let manifest = h.state().session.scanned.as_ref().unwrap().manifest.clone();
    let (id, t, media) = manifest
        .audio
        .iter()
        .filter(|a| a.format == audscan_core::Container::Bnk)
        .find_map(|a| a.tracks.iter().position(|t| t.id.is_some()).map(|i| (a.id, i, a.tracks[i].id.unwrap())))
        .expect("a bank with media");
    let event = audscan_core::formats::hirc::name_id("Play_Footstep_Gravel");
    let xml = format!(
        r#"<SoundBanksInfo><SoundBanks><SoundBank Id="1"><ShortName>Bank</ShortName><Media>
<File Id="{media}"><ShortName>Footstep_Gravel_01.wav</ShortName></File></Media><Events>
<Event Id="{event}" Name="Play_Footstep_Gravel"><MediaRefs><MediaRef Id="{media}"/></MediaRefs></Event>
</Events></SoundBank></SoundBanks></SoundBanksInfo>"#
    );
    std::fs::write(input.path.with_file_name("SoundbanksInfo.xml"), xml).unwrap();
    h.state_mut().request(Action::Rescan);
    settle(&mut h);

    let track = &h.state().session.audio().iter().find(|a| a.id == id).unwrap().tracks[t];
    assert_eq!(track.naming.wwise_name.as_deref(), Some("Footstep_Gravel_01.wav"));
    assert_eq!(track.naming.events[0].name.as_deref(), Some("Play_Footstep_Gravel"));
    assert!(h.state().session.log.iter().any(|l| l.text.starts_with("Wwise names from")));

    h.state_mut().filter = "gravel".into();
    h.state_mut().select(Selection { id, track: Some(t) });
    h.run_steps(3);
    let entry = h.state().session.audio().iter().find(|a| a.id == id).unwrap();
    if entry.tracks.len() > 1 {
        h.get_by_label_contains("tracks match the filter");
    }
    h.get_by_label("Footstep_Gravel_01");
    // In the tracks table and the player pane.
    assert!(h.query_all_by_label_contains("Play_Footstep_Gravel").count() >= 2);

    // Split files named after it; an edit there is imported.
    let out_dir = input.path.with_file_name("named");
    h.state_mut().name_split_files = true;
    h.state_mut().extract_to(out_dir.clone(), None, true, false);
    settle(&mut h);
    let entry = h.state().session.audio().iter().find(|a| a.id == id).unwrap().clone();
    let name = entry.tracks[t].named_split_filename(t).unwrap();
    assert!(name.ends_with(&format!("{media}_Footstep_Gravel_01.wem")), "{name}");
    let path = out_dir.join(entry.file.trim_end_matches(".bnk")).join(&name);
    let mut rng = audscan_fixtures::Rng::new(8);
    let track = &entry.tracks[t];
    std::fs::write(&path, audscan_fixtures::pcm_wem(track.channels.max(1), track.sample_rate.max(8000), 30, &mut rng)).unwrap();
    h.state_mut().import_edits_from(out_dir);
    settle(&mut h);
    assert_eq!(h.state().session.edit_path(Selection { id, track: Some(t) }), Some(&path));
}
