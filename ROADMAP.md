# audscan roadmap

What to build next, in order. Scan, extract, split, WEM conversion, pack and the desktop app are done (see CLAUDE.md, Status). Each item says why it matters, what it covers, how to check it, and anything that needs a decision first.

## 1. Make replacements without Wwise

**Why.** Pack needs a WEM for a WEM, so anyone replacing a sound needs the Wwise authoring tool. Two kinds of WEM need no real encoder.

**1a. WAV → Wwise PCM WEM. Done** (`convert/encode.rs`, `audscan encode`, pack takes `X.wav` beside `X.wem`, GUI Replace… takes WAVs; see CLAUDE.md, Pack). Any bit depth is made 16-bit. Checked on a real BioShock bank, and vgmstream decodes the new WEMs to exactly the WAVs given. Still open: a game loads a bank with a WAV-made WEM (by hand).

**1b. Ogg Opus → Wwise Opus (0x3041). Done** (`ogg_opus_to_wem`; `encode`, pack (`X.opus` or `X.ogg` beside `X.wem`) and GUI Replace… take Ogg Opus; mono and stereo). Checked on Aniimo's real Opus WEMs: round-tripped through Ogg, 2,710 of 2,710 come back with fmt, seek and data identical to Wwise's, and a real bank with a track replaced plays right in vgmstream. Still open:
- Ordinary encoders: checked with opusenc (opus-tools 0.2, libopus 1.3): mono and stereo, default, SILK (12k), hybrid (24k), 60 ms and 2.5 ms frames, hard CBR; vgmstream decodes every WEM to exactly the `.opus`'s samples, at the source's length. ffmpeg not tried.
- A game on Wwise 2019.2.3+ loads one (by hand; Aniimo would do).
- More than 2 channels (Wwise's mapping 1 with its fixed stream layout).

Not planned: Ogg Vorbis → Wwise Vorbis or FSB5 Vorbis. These need setups that match Wwise's codebook table or FMOD's setup CRCs, which an ordinary encoder doesn't produce.

## 2. Prefetch media alongside streamed media

**Why.** A streamed WEM keeps its first part as prefetch media in a BNK. Replace the streamed file (in a PCK or loose) and leave the prefetch, and the game plays the old sound's start and then the new one.

**Done** (`convert/prefetch.rs`; see CLAUDE.md, Pack). A whole WEM, WAV or Ogg Opus given for prefetch media is cut the way Wwise does it: after the first whole packet that reaches 100 ms, when the old prefetch was that long, or else as long as the old prefetch. On real pairs (Aniimo's 428 prefetch media and their loose WEMs; BioShock's banks and their PCK streams, Vorbis and IMA), packing each prefetch with its own stream gives the bank back unchanged. A prefetch swapped for another sound gets exactly the bytes Wwise had cut for that sound. Packing a PCK whose streams change adds a note to update the banks too.

Found along the way, and fixed: HIRC records each media's size (and in 2013 Wwise its offset in the bank) 8 or 12 bytes after its ID, not 4. Pack only checked 4 bytes on, so real banks it packed kept stale values. Now every moved or resized media is updated (1,751 fields in one BioShock bank).

Still open:
- Finding the other half automatically: done for folders (item 3); packing one file at a time still needs both packed by hand.
- Once Human's 938 prefetch media: their streams are loose WEMs inside `.npk` archives, found by content rather than ID; not paired yet.
- A game loading a bank with a new prefetch (by hand).

## 3. Directory input

**Why.** `scan`, `extract` and `pack` took one file; a game is hundreds of archives, and a mod often touches several.

**Done in the CLI** (`tree.rs`, CLI `folder.rs`; see README, Folders). `scan DIR` scans files in parallel and writes one manifest: version 2, a version 1 manifest per file, so version 1 manifests still load. `extract DIR -d out/` mirrors the tree; `pack DIR -d out/ -o mod/` writes only the files that change, and nothing unless all of them pack. Pack also links a streamed sound's halves by ID within a language: edit the stream or the prefetch and the other copies follow (item 2's open point). Checked on Once Human's whole folder (122 GB, 30 s warm, same results as file by file), BioShock's DLCA audio and Aniimo's banks.

Still open:
- GUI: open a folder, file strip shows every file.
- Several files or a glob as input (only one file or one folder now).

## 4. Wwise names

**Done** (`formats/hirc.rs`, `names.rs`; `scan --names`).
- HIRC read by bank version (wwiser's layouts, checked on v62 and v154): sounds and music tracks (their media, clips), every node's parent, events, actions, dialogue events (decision-tree leaves). Version 62 streamed media have no offset or size in memory (wwiser says a size). `Links::build` follows play actions and dialogue trees down the hierarchy, across all banks of a folder, keeping every copy of an ID (localized sounds differ per language).
- Names: `SoundbanksInfo.xml`/`.json` read automatically (in a scanned folder, or a file's folder and the two above): media source file names, event/bank names, `MediaRefs`. `--names FILE`: any text, every line and word hashed (FNV-1 32-bit of the lowercase name; bank IDs equal the hash of their file names in all 3,484 real banks checked).
- Shown in `scan --tracks` and the manifest (`wwise_name`, `events` on tracks and loose `<ID>.wem`s).
- Real checks: Aniimo, all 41,875 `MediaRefs` pairs found from HIRC alone (9 more from music switches); every WEM named in Aniimo (42,063) and BioShock DLCA (77,801), 77,721 of the latter with events once dialogue events were read.
- GUI: done (tracks show the Wwise name, an Events column, tooltips with ID and every event; the filter matches names and events and narrows the tracks table; Audio > Load Wwise names…; a SoundbanksInfo near the file is read on open).
- Named split files: `extract --split --named [--names FILE]` writes `<ID>_<name>.<ext>` (`Track::named_split_filename`, `Naming::short_name`; at most 100 characters); `load_edits` finds `<ID>_*` files beside a track's plain name without needing names, records each edit's file (`FoundEdits::sources`); GUI checkbox Audio > Name split files after Wwise names. Real check: an Aniimo bank's 46 tracks named, an Ogg dropped on a named file packed back.
- Music warning: `pack` notes when a replaced media is a music clip's source and its new length differs from the clip's stored source length by ≥ 1 ms (`hirc::clips_of`, `pack::music_note`), from the file's own banks and `PackOptions::banks` (the folder's loose `.bnk`/`.pck` in folder pack). Stored lengths equal the WEMs' (936 real clips). Real checks: Aniimo `Media/287662267.wem` (folder) and a BioShock PCK stream warned about. Pack doesn't change clips or segment lengths (that would need the music segment's markers too).
- `STID` bank names: a bank names itself from its `STID` entry for its own BKHD ID (`bnk::own_name`), as do PCK `bnk` tracks; a name list that doesn't know the bank keeps it. Older Wwise only: BioShock DLCA 184 of 190 banks (all equal to their file names; the other 6 have no `STID`), none in Aniimo or Once Human. The GUI's Contents column shows it before the track list.
- Still to do: the GUI looks only at the open file's banks for music.

## 5. FSB5 Vorbis → Ogg

**Why.** FMOD Vorbis (all 2,509 Slay the Spire 2 tracks) splits only to `.fsb`, and the GUI can't play it.
- FMOD strips the Vorbis setup header and keeps a CRC32 of it; a table of known setups rebuilds it (vgmstream has one). Then rewrap packets as `vorbis.rs` does.
- **Ask first:** where the setup table comes from and its license (vgmstream is ISC, already in `data/COPYING-vgmstream`; check the table's own origin) before downloading it.
- Check: all 2,509 StS2 tracks convert; vgmstream decodes each to the same samples; the GUI plays them.

## 6. More formats and sources

- **CRI:** ADX, HCA (`HCA\0`, possibly with the top bit of each magic byte set when encrypted), AWB (`AFS2`) and ACB (`@UTF`). Common in Japanese games; not on CLAUDE.md's build order yet.
- **From CLAUDE.md's build order:** FSB3, XWB/XSB, AIFF/AIFC, MP3 frames (opt-in).
- **Inside compressed streams** through `zscan-core` (Unity LZ4 bundles, zlib paks): scan the decompressed data and report a nested offset.

## 7. Smaller items

- `extract --dedupe`: write each CRC once; the manifest records duplicates.
- Loop points in WAV output: a `smpl` chunk in converted PCM/IMA/PTADPCM WAVs (from the WEM's `smpl`) and in split FSB4/FSB5 WAVs (from their loop fields).
- Conversion gaps: Opus 0x3040 and 0x3039, Opus with more than 2 channels (mapping family 1), Vorbis 0x28/0x2C layouts and inline codebooks.
- Pack gaps: FSB4 tracks one by one; growing a file mid-archive (needs the archive's index).
- GUI: search by ID or name, multi-select extract/convert, playback outside Windows (needs a GPL-2.0-compatible backend; cpal is Apache-only).
