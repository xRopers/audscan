//! Folders: linking a streamed sound's edits to its other copies.

use std::collections::BTreeMap;
use std::path::Path;

use audscan_core::{AudioEdit, Edits, Manifest, ScanOptions, SourceInfo, link_streamed, scan};
use audscan_fixtures::{self as fx, PckFile, Rng};

fn manifest(path: &str, data: &[u8]) -> Manifest {
    let opts = ScanOptions::default();
    Manifest::new(SourceInfo::describe(Path::new(path), data), opts.clone(), &scan(data, &opts).audio)
}

fn track_edit(index: usize, bytes: &[u8]) -> Edits {
    BTreeMap::from([(0, AudioEdit::Tracks(BTreeMap::from([(index, bytes.to_vec())])))])
}

#[test]
fn a_streamed_sound_edited_once_reaches_its_copies_in_the_same_language() {
    let mut rng = Rng::new(9);
    let (english, french) = (fx::pcm_wem(1, 48000, 6000, &mut rng), fx::pcm_wem(1, 48000, 6000, &mut rng));
    let streams = [PckFile { id: 20, language: 1, bytes: english.clone() }, PckFile { id: 20, language: 2, bytes: french.clone() }];
    let (pck, _) = fx::pck(&[(0, "sfx"), (1, "english(us)"), (2, "french(france)")], &[], &streams, None, 16);
    let pck = manifest("Packs/streams.pck", &pck);
    let en = pck.audio[0].tracks.iter().position(|t| t.language.as_deref() == Some("english(us)")).unwrap();
    let bank = |wem: &[u8], rng: &mut Rng| fx::bnk(false, 0x88, &[(20, wem[..500].to_vec())], rng).0;
    let bank_en = manifest("Banks/English(US)/vo.bnk", &bank(&english, &mut rng));
    let bank_fr = manifest("Banks/French(France)/vo.bnk", &bank(&french, &mut rng));
    let bank_any = manifest("Banks/vo.bnk", &bank(&english, &mut rng));
    let loose = manifest("Media/20.wem", &english);
    let others = || vec![bank_en.clone(), bank_fr.clone(), bank_any.clone(), loose.clone()];

    // The English stream edited: its English and unlocalized copies follow, the French don't.
    let new = fx::pcm_wem(1, 48000, 9000, &mut rng);
    let mut edited = vec![(pck.clone(), track_edit(en, &new))];
    let notes = link_streamed(&mut edited, others()).unwrap();
    let files: Vec<_> = edited.iter().map(|(m, _)| m.source.path.as_str()).collect();
    assert_eq!(files, ["Packs/streams.pck", "Banks/English(US)/vo.bnk", "Banks/vo.bnk", "Media/20.wem"]);
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert_eq!(notes[0], "Banks/English(US)/vo.bnk: prefetch media 20 given the new sound edited in Packs/streams.pck");
    assert_eq!(edited[1].1, track_edit(0, &new));
    assert_eq!(edited[3].1, BTreeMap::from([(0, AudioEdit::File(new.clone()))]));
    assert_eq!(edited[0].1, track_edit(en, &new), "the French stream keeps its sound");

    // Edited from the bank's side, the stream follows.
    let mut edited = vec![(bank_en.clone(), track_edit(0, &new))];
    link_streamed(&mut edited, vec![pck.clone()]).unwrap();
    assert_eq!(edited[1].1, track_edit(en, &new));

    // Prefetch media given already cut can't stand for the whole sound.
    let mut edited = vec![(bank_en.clone(), track_edit(0, &new[..600]))];
    assert!(link_streamed(&mut edited, others()).unwrap().is_empty());
    assert_eq!(edited.len(), 1);

    // Two different edits of one sound.
    let other = fx::pcm_wem(1, 48000, 7000, &mut rng);
    let mut edited = vec![(pck.clone(), track_edit(en, &new)), (bank_en.clone(), track_edit(0, &other))];
    let err = link_streamed(&mut edited, Vec::new()).unwrap_err();
    assert_eq!(err, "sound 20 is edited differently in Packs/streams.pck and Banks/English(US)/vo.bnk; keep one");
}
