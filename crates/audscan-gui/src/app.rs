//! The window: menus, the table of everything found, the details pane with a bank's
//! tracks and the selected sound's waveform and playback, and the pack window that puts
//! replaced sounds back. State lives in [`Session`]; slow work runs through [`Jobs`] and
//! [`Previewer`].

use std::path::PathBuf;
use std::sync::Arc;

use audscan_core::{AudioEntry, Naming, Track};
use egui::{Align, Color32, Key, Layout, Modifiers, RichText, Sense, Ui, ViewportCommand};
use egui_extras::{Column, TableBuilder};

use crate::jobs::{Jobs, finish};
use crate::player::Player;
use crate::preview::{PreviewKey, Previewer};
use crate::session::{self, EditSource, Level, Preview, Selection, Session, clock, entry_seconds, human_size, length};
use crate::widgets::{REJECTED_COLOR, file_strip, format_color, muted, waveform};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenFile(PathBuf),
    Rescan,
    Close,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Offset,
    Size,
    Format,
    Codec,
    Channels,
    Rate,
    Length,
    Contents,
}

pub struct App {
    pub session: Session,
    pub jobs: Jobs,
    /// The context of the last frame drawn (for windows, repaints and viewport commands).
    ctx: egui::Context,
    pub preview: Previewer,
    player: Player,
    /// What's playing, and from which frame the last play started.
    playing: Option<Selection>,
    pub selected: Option<Selection>,
    scroll_to_selected: bool,
    sort: (SortKey, bool),
    pub filter: String,
    show_log: bool,
    pub show_rejected: bool,
    pub show_pack: bool,
    /// Split Wwise tracks get their Wwise names after their IDs (`{id}_{name}.wem`).
    pub name_split_files: bool,
    /// Play the original of an edited sound instead of its replacement.
    pub show_original: bool,
    /// An action waiting for the user to agree to discard unpacked edits.
    pub confirm: Option<Action>,
    /// Set once the user agreed to exit, so the window may close.
    allow_close: bool,
    title: String,
}

impl App {
    pub fn new() -> Self {
        Self {
            session: Session::default(),
            jobs: Jobs::default(),
            ctx: egui::Context::default(),
            preview: Previewer::default(),
            player: Player::default(),
            playing: None,
            selected: None,
            scroll_to_selected: false,
            sort: (SortKey::Offset, true),
            filter: String::new(),
            show_log: false,
            show_rejected: false,
            show_pack: false,
            name_split_files: false,
            show_original: false,
            confirm: None,
            allow_close: false,
            title: String::new(),
        }
    }

    // ----- actions -------------------------------------------------------------------

    /// Do `action`, first asking whether to discard edits that haven't been packed.
    pub fn request(&mut self, action: Action) {
        if self.session.edits.is_empty() {
            self.perform(action);
        } else {
            self.confirm = Some(action);
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::OpenFile(path) => self.open_file(path),
            Action::Rescan => self.rescan(),
            Action::Close => {
                self.deselect();
                self.session.close();
            }
            Action::Exit => {
                self.allow_close = true;
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    fn open_file(&mut self, path: PathBuf) {
        self.deselect();
        let opts = self.session.scan_options.clone();
        let names = self.session.names.clone();
        self.jobs.start("Opening and scanning", move || {
            finish("Open", session::open_and_scan(&path, &opts, &names), Session::set_opened)
        });
    }

    fn rescan(&mut self) {
        let Some(file) = &self.session.file else { return };
        let file = session::OpenFile { path: file.path.clone(), data: file.data.clone() };
        let opts = self.session.scan_options.clone();
        let names = self.session.names.clone();
        self.deselect();
        self.jobs.start("Scanning", move || {
            let scanned = session::run_scan(&file, &opts, &names);
            Box::new(move |s: &mut Session| s.set_scanned(scanned))
        });
    }

    /// Select a file or a track, and start decoding it for the preview.
    pub fn select(&mut self, selection: Selection) {
        if self.selected != Some(selection) {
            self.stop();
            self.show_original = false;
        }
        self.selected = Some(selection);
        self.scroll_to_selected = true;
        self.request_preview();
    }

    /// What the preview should show for the selection: its replacement, if it has one and
    /// the original isn't asked for.
    pub fn preview_key(&self) -> Option<PreviewKey> {
        let selection = self.selected?;
        let edit = self.session.edit_path(selection).filter(|_| !self.show_original).cloned();
        Some(PreviewKey { selection, edit, generation: self.session.edits_generation })
    }

    /// Start decoding the selection's preview, unless it's shown or on its way already.
    fn request_preview(&mut self) {
        let Some(key) = self.preview_key() else { return };
        let (Some(file), Some(entry)) = (&self.session.file, self.session.entry(key.selection.id)) else { return };
        // A bank as a whole isn't one sound: only its tracks are previewed.
        if key.selection.track.is_some() || entry.tracks.is_empty() {
            self.preview.request(key, file.data.clone(), entry.clone());
        }
    }

    fn deselect(&mut self) {
        self.stop();
        self.selected = None;
        self.preview.clear();
    }

    /// The selection's preview, once decoded.
    pub fn shown(&self) -> Option<&Result<Arc<Preview>, String>> {
        self.preview.get(&self.preview_key()?)
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some() && self.player.playing()
    }

    /// Play the selection from `fraction` (0 to 1) of the way in.
    pub fn play(&mut self, fraction: f32) {
        let Some(selection) = self.selected else { return };
        let Some(Ok(preview)) = self.shown() else { return };
        let pcm = preview.pcm.clone();
        let from = (f64::from(fraction.clamp(0.0, 1.0)) * pcm.frames() as f64) as u64;
        match self.player.play(pcm, from) {
            Ok(()) => self.playing = Some(selection),
            Err(e) => self.session.error(format!("Play: {e}")),
        }
    }

    pub fn stop(&mut self) {
        self.player.stop();
        self.playing = None;
    }

    fn toggle_play(&mut self) {
        if self.is_playing() { self.stop() } else { self.play(0.0) }
    }

    fn pick_and_open(&mut self) {
        if let Some(path) = rfd::FileDialog::new().set_title("Open a file to scan").pick_file() {
            self.request(Action::OpenFile(path));
        }
    }

    fn data(&self) -> Option<Arc<audscan_core::input::Input>> {
        self.session.file.as_ref().map(|f| f.data.clone())
    }

    fn save_item(&mut self, selection: Selection, convert: bool) {
        let (Some(data), Some(entry)) = (self.data(), self.session.entry(selection.id).cloned()) else { return };
        let name = session::item_file_name(&entry, selection.track);
        let title = if convert { "Save as Ogg or WAV" } else { "Save the file" };
        let Some(path) = rfd::FileDialog::new().set_title(title).set_file_name(&name).save_file() else { return };
        if self.session.file.as_ref().is_some_and(|f| same_file(&f.path, &path)) {
            self.session.error("Save: that's the file being scanned; choose another name");
            return;
        }
        self.jobs.start("Saving", move || {
            let result = if convert {
                session::save_converted(&data, &entry, selection.track, &path)
            } else {
                session::save_item(&data, &entry, selection.track, &path).map(|()| path)
            };
            finish("Save", result, |s, path| s.info(format!("saved {}", path.display())))
        });
    }

    /// Choose a replacement for a file or track, then check it (in the background) before
    /// taking it.
    pub fn replace_with_dialog(&mut self, selection: Selection) {
        let Some(entry) = self.session.entry(selection.id) else { return };
        let (kind, extensions): (&str, &[&str]) = match (selection.track.and_then(|t| entry.tracks.get(t)), entry.format) {
            (Some(t), _) if t.extension.as_deref() == Some("bnk") => ("a SoundBank", &["bnk"]),
            (Some(_), audscan_core::Container::Fsb5) if entry.codec.starts_with("PCM") => ("a WAV or one-track FSB5", &["wav", "fsb"]),
            (Some(_), audscan_core::Container::Fsb5) => ("a one-track FSB5", &["fsb"]),
            (Some(_), _) => ("a WEM, or a WAV or Ogg Opus to make one of", &["wem", "wav", "opus", "ogg"]),
            (None, audscan_core::Container::Riff) if entry.wwise => ("a WEM, or a WAV or Ogg Opus to make one of", &["wem", "wav", "opus", "ogg"]),
            (None, _) => ("a file of the same kind", &[entry.extension()]),
        };
        let title = format!("Replacement for {} ({kind})", session::describe(selection));
        let Some(path) = rfd::FileDialog::new().set_title(title).add_filter(kind, extensions).add_filter("All files", &["*"]).pick_file() else {
            return;
        };
        self.replace_with(selection, path);
    }

    /// Check `path` as a replacement for a file or track in the background; take it if it
    /// can go in.
    pub fn replace_with(&mut self, selection: Selection, path: PathBuf) {
        let (Some(data), Some(scanned)) = (self.data(), &self.session.scanned) else { return };
        let manifest = scanned.manifest.clone();
        self.jobs.start("Checking the replacement", move || {
            let result = session::check_replacement(&data, &manifest, selection, &path);
            finish("Replace", result, move |s, plan| {
                s.set_edit(selection, path);
                s.info(format!("{}: {}", session::describe(selection), session::placement_text(&plan)));
                for note in plan.notes {
                    s.warn(format!("{}: {note}", session::describe(selection)));
                }
            })
        });
    }

    fn load_names_with_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Wwise names: a SoundbanksInfo file, or a list of event or bank names")
            .add_filter("Name lists", &["xml", "json", "txt"])
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        self.jobs.start("Reading names", move || finish("Load names", session::load_names(&path), move |s, names| s.add_names(&path, names)));
    }

    fn import_with_dialog(&mut self) {
        let Some(dir) = rfd::FileDialog::new().set_title("Folder written by Extract, with edited files").pick_folder() else { return };
        self.import_edits_from(dir);
    }

    /// Take the edits found in a folder written by Extract (with split tracks).
    pub fn import_edits_from(&mut self, dir: PathBuf) {
        let (Some(data), Some(scanned)) = (self.data(), &self.session.scanned) else { return };
        let manifest = scanned.manifest.clone();
        self.jobs.start("Looking for edits", move || {
            finish("Import edits", session::import_edits(&data, &manifest, &dir), move |s, found| s.set_imported_edits(&dir, found))
        });
    }

    /// Pack the edits in the background: a dry run (`output` is `None`), or written there.
    pub fn start_pack(&mut self, output: Option<PathBuf>) {
        let (Some(data), Some(scanned)) = (self.data(), &self.session.scanned) else { return };
        let manifest = scanned.manifest.clone();
        let edits = self.session.edits.clone();
        let label = if output.is_some() { "Packing" } else { "Dry run" };
        self.jobs.start(label, move || {
            let result = session::read_edits(&edits).and_then(|edits| session::run_pack(&data, &manifest, &edits, output.as_deref()));
            finish("Pack", result, Session::set_pack_report)
        });
    }

    fn pick_pack_output(&mut self) {
        let Some(file) = &self.session.file else { return };
        let name = session::default_output_name(&file.path);
        let mut dialog = rfd::FileDialog::new().set_title("Write the packed file").set_file_name(&name);
        if let Some(dir) = file.path.parent() {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else { return };
        if same_file(&file.path, &path) {
            self.session.error("Pack: that's the file being scanned; the input is never overwritten, so choose another name");
            return;
        }
        self.start_pack(Some(path));
    }

    /// Extract everything (or only `only`) to a folder the user picks.
    fn extract_with_dialog(&mut self, only: Option<u32>, split: bool, convert: bool) {
        if let Some(dir) = rfd::FileDialog::new().set_title("Extract into folder").pick_folder() {
            self.extract_to(dir, only, split, convert);
        }
    }

    /// Extract into `dir` in the background (what the Extract menu items do after asking).
    pub fn extract_to(&mut self, dir: PathBuf, only: Option<u32>, split: bool, convert: bool) {
        let (Some(data), Some(scanned)) = (self.data(), &self.session.scanned) else { return };
        let manifest = scanned.manifest.clone();
        let named = self.name_split_files;
        self.jobs.start("Extracting", move || {
            let result = session::extract(&data, &manifest, only, &dir, split, convert, named);
            finish("Extract", result, move |s, r| {
                let mut text = format!("extracted {} file(s) to {}", r.files, dir.display());
                if split {
                    text += &format!(", {} split out", r.split);
                }
                if convert {
                    text += &format!(", {} converted to Ogg/WAV", r.converted);
                    if r.not_converted > 0 {
                        text += &format!(" ({} couldn't be: see extract --convert in the CLI for why)", r.not_converted);
                    }
                }
                s.info(text);
            })
        });
    }

    // ----- drawing -------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut Ui) {
        if self.ctx != *ui.ctx() {
            self.ctx = ui.ctx().clone();
            let waker = self.ctx.clone();
            self.jobs.set_waker(move || waker.request_repaint());
        }
        self.preview.poll();
        self.jobs.poll(&mut self.session);
        if self.selected.is_some_and(|s| self.session.entry(s.id).is_none()) {
            self.deselect();
        }
        // Edits may have changed what the selection's preview should show.
        self.request_preview();
        if self.playing.is_some() && self.shown().is_none() {
            self.stop();
        }
        if self.playing.is_some() && !self.player.playing() {
            self.playing = None;
        }
        self.handle_input(ui);
        self.update_title();

        egui::Panel::top("menu").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| self.menu_bar(ui));
            ui.add_space(2.0);
            self.toolbar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.session.scanned.is_some() {
            egui::Panel::top("strip").show(ui, |ui| {
                ui.add_space(4.0);
                self.strip(ui);
                ui.add_space(4.0);
            });
        }
        if self.selected.is_some() {
            egui::Panel::right("details").resizable(true).default_size(560.0).min_size(360.0).show(ui, |ui| self.details(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));

        self.log_window();
        self.rejected_window();
        self.pack_window();
        self.confirm_modal();
        if self.jobs.busy() || self.preview.loading() || self.is_playing() {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn handle_input(&mut self, ui: &Ui) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && !self.session.edits.is_empty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm = Some(Action::Exit);
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()));
        if let Some(path) = dropped
            && !self.jobs.busy()
        {
            self.request(Action::OpenFile(path));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) && !self.jobs.busy() {
            self.pick_and_open();
        }
        if ctx.memory(|m| m.focused().is_none()) {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
                self.toggle_play();
            }
            // Up and down move through the files (or a bank's tracks, once one is picked).
            let step = ctx.input(|i| i.key_pressed(Key::ArrowDown) as i64 - i.key_pressed(Key::ArrowUp) as i64);
            if step != 0 {
                self.step_selection(step);
            }
        }
    }

    fn step_selection(&mut self, step: i64) {
        if let Some(Selection { id, track: Some(t) }) = self.selected {
            let count = self.session.entry(id).map_or(0, |e| e.tracks.len());
            let next = (t as i64 + step).clamp(0, count as i64 - 1) as usize;
            self.select(Selection { id, track: Some(next) });
            return;
        }
        let view = self.view_order();
        let audio = self.session.audio();
        let pos = self.selected.and_then(|s| view.iter().position(|&i| audio[i].id == s.id));
        let next = match pos {
            Some(p) => (p as i64 + step).clamp(0, view.len() as i64 - 1) as usize,
            None => 0,
        };
        if let Some(&i) = view.get(next) {
            let id = audio[i].id;
            self.select(Selection { id, track: None });
        }
    }

    fn update_title(&mut self) {
        let title = match &self.session.file {
            Some(f) => format!("{} - audscan", f.path.file_name().map_or_else(|| f.path.display().to_string(), |n| n.to_string_lossy().into_owned())),
            None => "audscan".to_string(),
        };
        if title != self.title {
            self.ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui) {
        let busy = self.jobs.busy();
        let has_file = self.session.file.is_some();
        let has_audio = !self.session.audio().is_empty();
        ui.menu_button("File", |ui| {
            if ui.add_enabled(!busy, egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked() {
                ui.close();
                self.pick_and_open();
            }
            if ui.add_enabled(has_file && !busy, egui::Button::new("Scan again")).clicked() {
                ui.close();
                self.request(Action::Rescan);
            }
            if ui.add_enabled(has_file && !busy, egui::Button::new("Close")).clicked() {
                ui.close();
                self.request(Action::Close);
            }
            ui.separator();
            if ui.button("Exit").clicked() {
                ui.close();
                self.request(Action::Exit);
            }
        });
        ui.menu_button("Audio", |ui| {
            if ui.add_enabled(has_audio && !busy, egui::Button::new("Extract all…")).clicked() {
                ui.close();
                self.extract_with_dialog(None, false, false);
            }
            if ui
                .add_enabled(has_audio && !busy, egui::Button::new("Extract all, split and converted…"))
                .on_hover_text("Also every sound inside banks and packages, and every WEM as Ogg or WAV")
                .clicked()
            {
                ui.close();
                self.extract_with_dialog(None, true, true);
            }
            ui.checkbox(&mut self.name_split_files, "Name split files after Wwise names").on_hover_text(
                "Split Wwise sounds are written as <ID>_<name>.wem when their names are known, not just <ID>.wem. Import edits finds either",
            );
            ui.separator();
            match self.selected {
                Some(sel) => {
                    if ui.add_enabled(!busy, egui::Button::new("Save selected…")).clicked() {
                        ui.close();
                        self.save_item(sel, false);
                    }
                    if ui.add_enabled(!busy, egui::Button::new("Save selected as Ogg/WAV…")).clicked() {
                        ui.close();
                        self.save_item(sel, true);
                    }
                    if ui.add_enabled(!self.is_playing(), egui::Button::new("Play").shortcut_text("Space")).clicked() {
                        ui.close();
                        self.play(0.0);
                    }
                    if ui.add_enabled(self.is_playing(), egui::Button::new("Stop").shortcut_text("Space")).clicked() {
                        ui.close();
                        self.stop();
                    }
                    ui.separator();
                    if ui.add_enabled(!busy, egui::Button::new("Replace selected…")).clicked() {
                        ui.close();
                        self.replace_with_dialog(sel);
                    }
                    if ui.add_enabled(self.session.edit_path(sel).is_some(), egui::Button::new("Revert selected")).clicked() {
                        ui.close();
                        self.session.revert(sel);
                    }
                }
                None => {
                    ui.add_enabled(false, egui::Button::new("Select a sound for more"));
                }
            }
            ui.separator();
            if ui
                .add_enabled(!busy, egui::Button::new("Load Wwise names…"))
                .on_hover_text("A SoundbanksInfo.xml/.json, or any text with event or bank names in it. A SoundbanksInfo file near the opened file is read by itself")
                .clicked()
            {
                ui.close();
                self.load_names_with_dialog();
            }
            if ui
                .add_enabled(has_audio && !busy, egui::Button::new("Import edits from folder…"))
                .on_hover_text("A folder written by Extract (split), with some files replaced by edited ones")
                .clicked()
            {
                ui.close();
                self.import_with_dialog();
            }
            if ui.add_enabled(has_audio, egui::Button::new(format!("Pack… ({} edited)", self.session.edits.len()))).clicked() {
                ui.close();
                self.show_pack = true;
            }
        });
        ui.menu_button("View", |ui| {
            if ui.button("Rejected headers").clicked() {
                ui.close();
                self.show_rejected = true;
            }
            if ui.button("Log").clicked() {
                ui.close();
                self.show_log = true;
            }
        });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let busy = self.jobs.busy();
        let has_audio = !self.session.audio().is_empty();
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("Open…")).clicked() {
                self.pick_and_open();
            }
            if ui.add_enabled(has_audio && !busy, egui::Button::new("Extract all…")).clicked() {
                self.extract_with_dialog(None, true, true);
            }
            let edited = self.session.edits.len();
            let pack = if edited > 0 { format!("Pack {edited} edited…") } else { "Pack…".to_string() };
            if ui.add_enabled(has_audio, egui::Button::new(pack)).on_hover_text("Put replaced sounds back into a copy of the file").clicked() {
                self.show_pack = true;
            }
            ui.separator();
            ui.label("Filter:");
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("format, codec, name…").desired_width(200.0));
            if !self.filter.is_empty() && ui.small_button("×").on_hover_text("Clear the filter").clicked() {
                self.filter.clear();
            }
        });
    }

    fn strip(&mut self, ui: &mut Ui) {
        let Some(file) = &self.session.file else { return };
        let clicked = file_strip(ui, file.len(), self.session.audio(), self.session.rejected(), self.selected.map(|s| s.id));
        if let Some(id) = clicked {
            self.select(Selection { id, track: None });
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(job) = self.jobs.current() {
                ui.spinner();
                ui.label(format!("{}… {:.1} s", job.label, job.started.elapsed().as_secs_f64()));
            } else if let Some(line) = self.session.log.last() {
                let text = RichText::new(&line.text).color(level_color(ui, line.level));
                if ui.add(egui::Label::new(text).sense(Sense::click()).truncate()).on_hover_text("Show the log").clicked() {
                    self.show_log = true;
                }
            } else {
                ui.label("Open a file, or drop one on the window.");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(file) = &self.session.file {
                    ui.label(human_size(file.len()));
                    if self.session.scanned.is_some() {
                        ui.separator();
                        let rejected = self.session.rejected().len();
                        if rejected > 0 && ui.link(RichText::new(format!("{rejected} rejected")).color(REJECTED_COLOR)).clicked() {
                            self.show_rejected = true;
                        }
                        ui.label(format!("{} audio files", self.session.audio().len()));
                    }
                }
            });
        });
    }

    fn central(&mut self, ui: &mut Ui) {
        if self.session.file.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                ui.heading("audscan");
                ui.label("Find, play, extract and convert audio inside binary files.");
                ui.add_space(12.0);
                if ui.add_enabled(!self.jobs.busy(), egui::Button::new("Open a file…")).clicked() {
                    self.pick_and_open();
                }
                ui.add_space(8.0);
                ui.weak("or drop a file on this window");
            });
            return;
        }
        if self.session.audio().is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                if self.jobs.busy() {
                    ui.spinner();
                    return;
                }
                ui.label("No audio found.");
                let rejected = self.session.rejected().len();
                if rejected > 0 && ui.link(format!("{rejected} header(s) look like audio but can't be used")).clicked() {
                    self.show_rejected = true;
                }
            });
            return;
        }
        self.table(ui);
    }

    /// Indices into the manifest's audio, filtered and sorted.
    fn view_order(&self) -> Vec<usize> {
        let audio = self.session.audio();
        let needle = self.filter.trim().to_lowercase();
        let mut view: Vec<usize> = (0..audio.len())
            .filter(|&i| {
                let a = &audio[i];
                needle.is_empty()
                    || a.label().to_lowercase().contains(&needle)
                    || a.codec.to_lowercase().contains(&needle)
                    || contents(a).to_lowercase().contains(&needle)
                    || naming_matches(&a.naming, &needle)
                    || a.tracks.iter().any(|t| track_matches(t, &needle))
                    || format!("{:#x}", a.offset).contains(&needle)
            })
            .collect();
        let (key, ascending) = self.sort;
        view.sort_by(|&x, &y| {
            let (a, b) = (&audio[x], &audio[y]);
            let order = match key {
                SortKey::Offset => a.offset.cmp(&b.offset),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Format => a.label().cmp(&b.label()),
                SortKey::Codec => a.codec.cmp(&b.codec),
                SortKey::Channels => a.channels.cmp(&b.channels),
                SortKey::Rate => a.sample_rate.cmp(&b.sample_rate),
                SortKey::Length => entry_seconds(a).unwrap_or(-1.0).total_cmp(&entry_seconds(b).unwrap_or(-1.0)),
                SortKey::Contents => contents(a).cmp(&contents(b)),
            };
            if ascending { order.then(a.offset.cmp(&b.offset)) } else { order.reverse() }
        });
        view
    }

    fn table(&mut self, ui: &mut Ui) {
        ui.style_mut().interaction.selectable_labels = false;
        let view = self.view_order();
        let audio = self.session.audio();
        let selected = self.selected.map(|s| s.id);
        let mut clicked = None;
        let mut sort = self.sort;
        let mut table = TableBuilder::new(ui)
            .id_salt("files")
            .striped(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::auto().at_least(90.0))
            .column(Column::auto().at_least(70.0))
            .column(Column::auto().at_least(60.0))
            .column(Column::auto().at_least(130.0))
            .column(Column::auto().at_least(30.0))
            .column(Column::auto().at_least(50.0))
            .column(Column::auto().at_least(60.0))
            .column(Column::remainder().at_least(100.0));
        if self.scroll_to_selected {
            if let Some(row) = selected.and_then(|id| view.iter().position(|&i| audio[i].id == id)) {
                table = table.scroll_to_row(row, Some(Align::Center));
            }
            self.scroll_to_selected = false;
        }
        let headers = [
            ("Offset", SortKey::Offset),
            ("Size", SortKey::Size),
            ("Format", SortKey::Format),
            ("Codec", SortKey::Codec),
            ("Ch", SortKey::Channels),
            ("Rate", SortKey::Rate),
            ("Length", SortKey::Length),
            ("Contents", SortKey::Contents),
        ];
        table
            .header(22.0, |mut header| {
                for (label, key) in headers {
                    header.col(|ui| {
                        let arrow = match sort {
                            (k, true) if k == key => " ⏶",
                            (k, false) if k == key => " ⏷",
                            _ => "",
                        };
                        if ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).strong()).frame(false)).clicked() {
                            sort = if sort.0 == key { (key, !sort.1) } else { (key, true) };
                        }
                    });
                }
            })
            .body(|mut body| {
                let row_height = body.ui_mut().text_style_height(&egui::TextStyle::Body) + 4.0;
                body.rows(row_height, view.len(), |mut row| {
                    let a = &audio[view[row.index()]];
                    row.set_selected(selected == Some(a.id));
                    row.col(|ui| {
                        ui.monospace(format!("{:#010x}", a.offset));
                    });
                    row.col(|ui| {
                        ui.label(human_size(a.size));
                    });
                    row.col(|ui| {
                        ui.colored_label(format_color(a), a.label());
                    });
                    row.col(|ui| {
                        ui.label(&a.codec);
                    });
                    row.col(|ui| {
                        ui.label(if a.channels > 0 { a.channels.to_string() } else { String::new() });
                    });
                    row.col(|ui| {
                        ui.label(if a.sample_rate > 0 { a.sample_rate.to_string() } else { String::new() });
                    });
                    row.col(|ui| {
                        ui.label(length(entry_seconds(a)));
                    });
                    row.col(|ui| {
                        if self.session.edits.contains_key(&a.id) {
                            ui.colored_label(EDITED_COLOR, "edited");
                        }
                        ui.add(egui::Label::new(contents(a)).truncate());
                    });
                    if row.response().clicked() {
                        clicked = Some(a.id);
                    }
                });
            });
        self.sort = sort;
        if let Some(id) = clicked {
            self.select(Selection { id, track: None });
            self.scroll_to_selected = false;
        }
    }

    fn details(&mut self, ui: &mut Ui) {
        let Some(selection) = self.selected else { return };
        let Some(entry) = self.session.entry(selection.id).cloned() else { return };
        ui.add_space(4.0);
        ui.heading(format!("{} at {:#x}", entry.label(), entry.offset));
        egui::Grid::new("facts").num_columns(2).spacing([16.0, 3.0]).show(ui, |ui| {
            let fact = |ui: &mut Ui, name: &str, value: String| {
                ui.weak(name);
                ui.label(value);
                ui.end_row();
            };
            fact(ui, "Codec", entry.codec.clone());
            if entry.channels > 0 {
                fact(ui, "Channels", entry.channels.to_string());
                fact(ui, "Sample rate", format!("{} Hz", entry.sample_rate));
            }
            if let Some(s) = entry_seconds(&entry) {
                fact(ui, "Length", length(Some(s)));
            }
            fact(ui, "Size", format!("{} ({} bytes)", human_size(entry.size), entry.size));
            fact(ui, "Extracted as", entry.file.clone());
        });
        if let Some(note) = &entry.note {
            ui.colored_label(ui.visuals().warn_fg_color, note);
        }
        ui.horizontal(|ui| {
            let busy = self.jobs.busy();
            let whole = Selection { id: entry.id, track: None };
            if ui.add_enabled(!busy, egui::Button::new("Save file…")).clicked() {
                self.save_item(whole, false);
            }
            if entry.wwise && entry.tracks.is_empty() && ui.add_enabled(!busy, egui::Button::new("Save as Ogg/WAV…")).clicked() {
                self.save_item(whole, true);
            }
            if !entry.tracks.is_empty()
                && ui.add_enabled(!busy, egui::Button::new("Extract tracks…")).on_hover_text("Every track as a file of its own, WEMs also converted").clicked()
            {
                self.extract_with_dialog(Some(entry.id), true, true);
            }
            self.edit_buttons(ui, whole, &format!("the whole {}", entry.label()));
        });
        if let Some(edit) = self.session.edits.get(&entry.id) {
            let text = match edit {
                EditSource::File(path) => format!("Replaced by {}", path.display()),
                EditSource::Tracks(tracks) => format!("{} track(s) replaced", tracks.len()),
            };
            ui.add(egui::Label::new(RichText::new(text).color(EDITED_COLOR)).truncate());
        }
        ui.separator();

        if !entry.tracks.is_empty() {
            ui.label(RichText::new(format!("{} tracks", entry.tracks.len())).strong());
            self.tracks_table(ui, &entry);
            ui.separator();
        }
        self.player_pane(ui, &entry, selection);
    }

    /// Replace and Revert for a file or track.
    fn edit_buttons(&mut self, ui: &mut Ui, selection: Selection, what: &str) {
        let busy = self.jobs.busy();
        if ui.add_enabled(!busy, egui::Button::new("Replace…")).on_hover_text(format!("Choose a file to put in place of {what} when packing")).clicked() {
            self.replace_with_dialog(selection);
        }
        if self.session.edit_path(selection).is_some() && ui.button("Revert").on_hover_text("Forget the replacement").clicked() {
            self.session.revert(selection);
        }
    }

    fn tracks_table(&mut self, ui: &mut Ui, entry: &AudioEntry) {
        ui.push_id("tracks", |ui| {
            ui.style_mut().interaction.selectable_labels = false;
            let current = self.selected.and_then(|s| s.track);
            let edited: Vec<usize> = match self.session.edits.get(&entry.id) {
                Some(EditSource::Tracks(tracks)) => tracks.keys().copied().collect(),
                _ => Vec::new(),
            };
            let needle = self.filter.trim().to_lowercase();
            let mut rows: Vec<usize> = (0..entry.tracks.len()).filter(|&i| track_matches(&entry.tracks[i], &needle)).collect();
            if rows.is_empty() {
                rows = (0..entry.tracks.len()).collect();
            } else if rows.len() < entry.tracks.len() {
                ui.weak(format!("{} of {} tracks match the filter", rows.len(), entry.tracks.len()));
            }
            let named = entry.tracks.iter().any(|t| !t.naming.is_empty());
            let mut clicked = None;
            TableBuilder::new(ui)
                .id_salt("tracks")
                .striped(true)
                .sense(Sense::click())
                .max_scroll_height(260.0)
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::auto().at_least(30.0))
                .column(Column::auto().at_least(140.0))
                .column(Column::auto().at_least(40.0))
                .column(Column::auto().at_least(110.0))
                .column(Column::auto().at_least(30.0))
                .column(Column::auto().at_least(50.0))
                .column(Column::auto().at_least(50.0))
                .column(Column::remainder().at_least(if named { 120.0 } else { 0.0 }))
                .header(20.0, |mut header| {
                    for label in ["#", "Name", "Type", "Codec", "Ch", "Rate", "Length", if named { "Events" } else { "" }] {
                        header.col(|ui| {
                            ui.strong(label);
                        });
                    }
                })
                .body(|body| {
                    let row_height = 20.0;
                    body.rows(row_height, rows.len(), |mut row| {
                        let i = rows[row.index()];
                        let t = &entry.tracks[i];
                        row.set_selected(current == Some(i));
                        row.col(|ui| {
                            ui.label(i.to_string());
                        });
                        row.col(|ui| {
                            let shown = track_name(t);
                            let name = match &t.language {
                                Some(lang) if lang != "sfx" => format!("{shown} [{lang}]"),
                                _ => shown,
                            };
                            if edited.contains(&i) {
                                ui.colored_label(EDITED_COLOR, "edited");
                            }
                            ui.add(egui::Label::new(name).truncate());
                        });
                        row.col(|ui| {
                            ui.label(t.extension.as_deref().unwrap_or(""));
                        });
                        row.col(|ui| {
                            ui.label(t.codec.as_deref().unwrap_or(&entry.codec));
                        });
                        row.col(|ui| {
                            ui.label(if t.channels > 0 { t.channels.to_string() } else { String::new() });
                        });
                        row.col(|ui| {
                            ui.label(if t.sample_rate > 0 { t.sample_rate.to_string() } else { String::new() });
                        });
                        row.col(|ui| {
                            let seconds = t.samples.filter(|_| t.sample_rate > 0).map(|s| s as f64 / f64::from(t.sample_rate));
                            ui.label(length(seconds));
                        });
                        row.col(|ui| {
                            if !t.naming.events.is_empty() {
                                let events: Vec<String> = t.naming.events.iter().map(ToString::to_string).collect();
                                ui.add(egui::Label::new(events.join(", ")).truncate());
                            }
                        });
                        let response = row.response();
                        let hover = track_hover(t);
                        let response = if hover.is_empty() { response } else { response.on_hover_text(hover) };
                        if response.clicked() {
                            clicked = Some(i);
                        }
                    });
                });
            if let Some(i) = clicked {
                self.select(Selection { id: entry.id, track: Some(i) });
            }
        });
    }

    fn player_pane(&mut self, ui: &mut Ui, entry: &AudioEntry, selection: Selection) {
        if selection.track.is_none() && !entry.tracks.is_empty() {
            ui.weak("Pick a track to play it.");
            return;
        }
        if let Some(i) = selection.track {
            let t = &entry.tracks[i];
            ui.label(RichText::new(format!("Track {i}: {}", track_name(t))).strong());
            if !t.naming.events.is_empty() {
                ui.label(t.naming.summary(3)).on_hover_text(track_hover(t));
            }
            ui.horizontal(|ui| {
                let busy = self.jobs.busy();
                if ui.add_enabled(!busy, egui::Button::new("Save track…")).clicked() {
                    self.save_item(selection, false);
                }
                if t.extension.as_deref() == Some("wem") && ui.add_enabled(!busy, egui::Button::new("Save as Ogg/WAV…")).clicked() {
                    self.save_item(selection, true);
                }
                if t.extension.is_some() {
                    self.edit_buttons(ui, selection, "this track");
                }
            });
            if let Some(note) = &t.note {
                ui.colored_label(ui.visuals().warn_fg_color, note);
            }
        }
        if let Some(path) = self.session.edit_path(selection).cloned() {
            let text = RichText::new(format!("Replaced by {}", path.display())).color(EDITED_COLOR);
            ui.add(egui::Label::new(text).truncate()).on_hover_text(path.display().to_string());
            ui.horizontal(|ui| {
                ui.label("Play:");
                let mut original = self.show_original;
                ui.radio_value(&mut original, false, "the replacement");
                ui.radio_value(&mut original, true, "the original");
                if original != self.show_original {
                    self.stop();
                    self.show_original = original;
                    self.request_preview();
                }
            });
        }
        match self.shown().cloned() {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Decoding…");
                });
            }
            Some(Err(e)) => {
                ui.colored_label(muted(ui), format!("Can't play this: {e}"));
            }
            Some(Ok(preview)) => {
                let total = preview.pcm.frames().max(1);
                let position = if self.playing == Some(selection) { self.player.position() } else { None };
                let fraction = position.map(|p| p as f32 / total as f32);
                if let Some(at) = waveform(ui, &preview.peaks, fraction, 120.0) {
                    self.play(at);
                }
                ui.horizontal(|ui| {
                    if self.is_playing() && self.playing == Some(selection) {
                        if ui.button("Stop").clicked() {
                            self.stop();
                        }
                    } else if ui.button("Play").clicked() {
                        self.play(0.0);
                    }
                    let rate = f64::from(preview.pcm.sample_rate.max(1));
                    let now = position.map_or(0.0, |p| p as f64 / rate);
                    ui.monospace(format!("{} / {}", clock(now), clock(preview.pcm.seconds())));
                    ui.weak("click the waveform to play from there; Space plays and stops");
                });
            }
        }
    }

    fn pack_window(&mut self) {
        let mut open = self.show_pack;
        let (mut dry_run, mut write, mut open_packed, mut revert) = (false, false, None, None);
        egui::Window::new("Pack").open(&mut open).default_size([720.0, 380.0]).show(&self.ctx.clone(), |ui| {
            let busy = self.jobs.busy();
            if self.session.edits.is_empty() {
                ui.label("No edits yet. Replace a file or one of a bank's tracks from the details pane or the Audio menu, or import a folder written by Extract in which you've replaced files.");
            } else {
                ui.label(format!("{} edited file(s):", self.session.edits.len()));
                egui::ScrollArea::vertical().id_salt("pack-edits").max_height(140.0).show(ui, |ui| {
                    egui::Grid::new("pack-edits").striped(true).num_columns(3).spacing([12.0, 3.0]).show(ui, |ui| {
                        for (&id, edit) in &self.session.edits {
                            for (track, path) in edit.files() {
                                let selection = Selection { id, track };
                                ui.label(session::describe(selection));
                                ui.label(path.display().to_string());
                                if ui.small_button("Revert").clicked() {
                                    revert = Some(selection);
                                }
                                ui.end_row();
                            }
                        }
                    });
                });
            }
            ui.add_space(6.0);
            ui.weak("Banks and packages are rebuilt around new tracks. A file that shrinks is padded to keep its place; one that grows only fits at the end of the file (size fields in front of it are updated). The input is never changed: the output is a new file, read back and checked before it's kept.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can = !busy && !self.session.edits.is_empty();
                if ui.add_enabled(can, egui::Button::new("Dry run")).clicked() {
                    dry_run = true;
                }
                if ui.add_enabled(can, egui::Button::new("Write packed file…")).clicked() {
                    write = true;
                }
            });
            if let Some(report) = &self.session.last_pack {
                ui.separator();
                egui::ScrollArea::vertical().id_salt("pack-report").show(ui, |ui| {
                    egui::Grid::new("pack-report").striped(true).num_columns(4).spacing([12.0, 3.0]).show(ui, |ui| {
                        for h in ["#", "Offset", "Size", "Result"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for plan in &report.audio {
                            ui.label(plan.id.to_string());
                            ui.monospace(format!("{:#x}", plan.offset));
                            ui.label(format!("{} -> {}", human_size(plan.old_size), human_size(plan.new_size)));
                            ui.vertical(|ui| {
                                let what = match &plan.outcome {
                                    audscan_core::Outcome::Replaced => "replaced".to_string(),
                                    audscan_core::Outcome::TracksReplaced(t) => format!("{} track(s) replaced", t.len()),
                                    audscan_core::Outcome::Unchanged => String::new(),
                                };
                                ui.label(format!("{what}{}{}", if what.is_empty() { "" } else { "; " }, session::placement_text(plan)));
                                for note in &plan.notes {
                                    ui.colored_label(ui.visuals().warn_fg_color, note);
                                }
                            });
                            ui.end_row();
                        }
                    });
                    for f in &report.fields {
                        ui.label(format!("Size field at {:#x}: {} -> {} (it measures {})", f.offset, f.old, f.new, f.measures));
                    }
                    if report.output_len != report.input_len {
                        ui.label(format!("The output is {} bytes; the input is {}.", report.output_len, report.input_len));
                    }
                    match &report.written {
                        Some(path) => {
                            ui.horizontal(|ui| {
                                ui.label(format!("Written and verified: {}", path.display()));
                                if ui.button("Open it").clicked() {
                                    open_packed = Some(path.clone());
                                }
                            });
                        }
                        None => {
                            ui.label(format!("Dry run: {} file(s) would change.", report.changed()));
                        }
                    }
                });
            }
        });
        self.show_pack = open;
        if let Some(selection) = revert {
            self.session.revert(selection);
        }
        if dry_run {
            self.start_pack(None);
        }
        if write {
            self.pick_pack_output();
        }
        if let Some(path) = open_packed {
            self.request(Action::OpenFile(path));
        }
    }

    fn confirm_modal(&mut self) {
        let Some(action) = self.confirm.clone() else { return };
        let what = match &action {
            Action::OpenFile(_) => "Open another file",
            Action::Rescan => "Scan again",
            Action::Close => "Close the file",
            Action::Exit => "Exit",
        };
        let mut choice = None;
        egui::Modal::new(egui::Id::new("confirm")).show(&self.ctx.clone(), |ui| {
            ui.set_max_width(380.0);
            ui.heading("Unpacked edits");
            ui.label(format!(
                "{what}? The {} edit(s) haven't been packed and will be forgotten (the replacement files stay where they are).",
                self.session.edits.len()
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Discard edits").clicked() {
                    choice = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(false);
                }
            });
        });
        match choice {
            Some(true) => {
                self.confirm = None;
                self.perform(action);
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }

    fn log_window(&mut self) {
        let mut open = self.show_log;
        egui::Window::new("Log").open(&mut open).default_size([640.0, 320.0]).show(&self.ctx.clone(), |ui| {
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
                for line in &self.session.log {
                    ui.colored_label(level_color(ui, line.level), &line.text);
                }
            });
        });
        self.show_log = open;
    }

    fn rejected_window(&mut self) {
        let mut open = self.show_rejected;
        egui::Window::new("Rejected headers").open(&mut open).default_size([560.0, 300.0]).show(&self.ctx.clone(), |ui| {
            ui.label("These look like audio but can't be used.");
            ui.add_space(4.0);
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                egui::Grid::new("rejected").striped(true).num_columns(3).spacing([12.0, 3.0]).show(ui, |ui| {
                    for r in self.session.rejected() {
                        ui.monospace(format!("{:#010x}", r.offset));
                        ui.label(r.container.name());
                        ui.label(&r.reason);
                        ui.end_row();
                    }
                });
            });
        });
        self.show_rejected = open;
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

/// A track's name as the tables show it: its Wwise name if known.
fn track_name(t: &Track) -> String {
    t.naming.short_name().map_or_else(|| t.display_name(), String::from)
}

fn naming_matches(n: &Naming, needle: &str) -> bool {
    n.wwise_name.as_ref().is_some_and(|w| w.to_lowercase().contains(needle))
        || n.events.iter().any(|e| e.name.as_ref().is_some_and(|name| name.to_lowercase().contains(needle)) || e.id.to_string() == needle)
}

/// Whether the filter picks this track (an empty filter picks every one).
fn track_matches(t: &Track, needle: &str) -> bool {
    needle.is_empty() || t.display_name().to_lowercase().contains(needle) || naming_matches(&t.naming, needle)
}

/// A track's ID, Wwise name, every event and note, for its row's tooltip.
fn track_hover(t: &Track) -> String {
    let mut lines = Vec::new();
    if t.naming.wwise_name.is_some() {
        lines.push(t.display_name());
    }
    if let Some(w) = &t.naming.wwise_name {
        lines.push(format!("Wwise source: {w}"));
    }
    for e in &t.naming.events {
        lines.push(match &e.name {
            Some(name) => format!("event {name} ({})", e.id),
            None => format!("event {}", e.id),
        });
    }
    if let Some(note) = &t.note {
        lines.push(note.clone());
    }
    lines.join("\n")
}

/// What the Contents column shows: a single track's name, or how many tracks and the first
/// few names; a bank that names itself (`STID`) has its name first.
pub fn contents(a: &AudioEntry) -> String {
    let tracks = track_contents(a);
    match a.naming.short_name() {
        Some(name) if tracks.is_empty() => name.to_string(),
        Some(name) => format!("{name} ({tracks})"),
        None => tracks,
    }
}

fn track_contents(a: &AudioEntry) -> String {
    match a.tracks.as_slice() {
        [] => String::new(),
        [one] => track_name(one),
        many => {
            let names: Vec<_> = many.iter().map(track_name).filter(|n| !n.is_empty()).take(3).collect();
            let more = if many.len() > names.len() && !names.is_empty() { ", …" } else { "" };
            let sep = if names.is_empty() { "" } else { ": " };
            format!("{} tracks{sep}{}{more}", many.len(), names.join(", "))
        }
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Marks edited files and tracks.
pub const EDITED_COLOR: Color32 = Color32::from_rgb(230, 150, 40);

fn level_color(ui: &Ui, level: Level) -> Color32 {
    match level {
        Level::Info => ui.visuals().text_color(),
        Level::Warn => ui.visuals().warn_fg_color,
        Level::Error => ui.visuals().error_fg_color,
    }
}
