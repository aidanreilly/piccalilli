use crate::device::Port;
use crate::library::{self, Entry};
use crate::protocol::{self as p, Model, Preset, Slot, CATEGORIES, NAME_LEN, SLOTS};
use crate::worker::{self, plan_slots, Cmd, Event};
use eframe::egui::{self, Align, Align2, Color32, FontId, Key, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const BG: Color32 = Color32::from_rgb(0x1C, 0x1E, 0x1B);
const PANE: Color32 = Color32::from_rgb(0x24, 0x27, 0x23);
const HOVER: Color32 = Color32::from_rgb(0x2E, 0x32, 0x2C);
const BUTTON: Color32 = Color32::from_rgb(0x36, 0x3B, 0x34);
const LINE: Color32 = Color32::from_rgb(0x3E, 0x43, 0x3B);
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEB, 0xE2);
const MUTED: Color32 = Color32::from_rgb(0xA3, 0xA8, 0x9A);
const MUSTARD: Color32 = Color32::from_rgb(0xE6, 0xB4, 0x2E);
const SELECTED: Color32 = Color32::from_rgb(0x57, 0x4A, 0x1E);
const ERROR: Color32 = Color32::from_rgb(0xF2, 0x8B, 0x74);
const ROW: f32 = 27.0;

enum Link {
    Off,
    Connecting,
    On { model: Model, firmware: String },
}

#[derive(Clone)]
enum Drag {
    Library,
    Device(u16),
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Library,
    Device,
}

enum Dialog {
    Confirm { title: String, body: String, action: String, cmd: Cmd },
    DeleteFiles(Vec<Entry>),
    RenameSlot(u16, String),
    RenameFile(Box<Entry>, String),
    Occupied { from: u16, to: u16 },
}

enum Picked {
    Import(Vec<PathBuf>),
    Folder(PathBuf),
    Restore(PathBuf),
}

#[derive(Default)]
struct List {
    filter: String,
    category: Option<u8>,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
}

impl List {
    fn matches(&self, name: &str, category: u8) -> bool {
        self.category.is_none_or(|c| c == category) && name.to_lowercase().contains(&self.filter.to_lowercase())
    }

    fn is_filtering(&self) -> bool {
        self.category.is_some() || !self.filter.is_empty()
    }

    fn click(&mut self, id: usize, visible: &[usize], modifiers: egui::Modifiers) {
        if modifiers.shift {
            let pos = |x: usize| visible.iter().position(|v| *v == x);
            if let (Some(a), Some(b)) = (self.anchor.and_then(pos), pos(id)) {
                self.selected = visible[a.min(b)..=a.max(b)].iter().copied().collect();
                return;
            }
        }
        if modifiers.command {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
        } else {
            self.selected = [id].into();
        }
        self.anchor = Some(id);
    }
}

pub struct App {
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    picked_tx: Sender<Picked>,
    picked_rx: Receiver<Picked>,
    ports: Vec<Port>,
    link: Link,
    auto_connect: bool,
    slots: Vec<Slot>,
    folder: PathBuf,
    entries: Vec<Entry>,
    lib: List,
    dev: List,
    busy: Option<(&'static str, usize, usize)>,
    status: Result<String, String>,
    dialog: Option<Dialog>,
}

fn count(n: usize) -> String {
    if n == 1 { "1 preset".into() } else { format!("{n} presets") }
}

impl App {
    pub fn new(cc: &eframe::CreationContext, simulate: Option<Model>) -> Self {
        style(&cc.egui_ctx);
        let (tx, worker_rx) = channel();
        let (worker_tx, rx) = channel();
        let (picked_tx, picked_rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, flag) = (cc.egui_ctx.clone(), cancel.clone());
        std::thread::spawn(move || worker::run(worker_rx, worker_tx, flag, Box::new(move || ctx.request_repaint())));
        if let Some(model) = simulate {
            let _ = tx.send(Cmd::ConnectSimulator(model));
        }
        let folder = library::load_folder();
        let mut app = Self {
            tx, rx, cancel, picked_tx, picked_rx,
            ports: vec![],
            link: Link::Off,
            auto_connect: simulate.is_none(),
            slots: vec![],
            folder,
            entries: vec![],
            lib: List::default(),
            dev: List::default(),
            busy: None,
            status: Ok("Ready".into()),
            dialog: None,
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let keep: Vec<(PathBuf, Option<u16>)> =
            self.lib.selected.iter().filter_map(|i| self.entries.get(*i)).map(|e| (e.path.clone(), e.slot)).collect();
        self.entries = library::scan(&self.folder);
        self.lib.selected = (0..self.entries.len())
            .filter(|i| keep.iter().any(|(path, slot)| *path == self.entries[*i].path && *slot == self.entries[*i].slot))
            .collect();
        self.lib.anchor = None;
    }

    fn send(&mut self, cmd: Cmd) {
        if self.busy.is_some() {
            self.status = Err("Wait for the current transfer to finish".into());
            return;
        }
        self.busy = Some(("Working", 0, 0));
        let _ = self.tx.send(cmd);
    }

    fn connect(&mut self, cmd: Cmd) {
        self.link = Link::Connecting;
        let _ = self.tx.send(cmd);
    }

    fn connected(&self) -> bool {
        self.model().is_some()
    }

    fn model(&self) -> Option<Model> {
        match self.link {
            Link::On { model, .. } => Some(model),
            _ => None,
        }
    }

    /// Explains why these presets cannot go to the connected synth, if they cannot.
    fn mismatch<'a>(&self, mut presets: impl Iterator<Item = &'a Preset>) -> Option<String> {
        let synth = self.model()?;
        let wrong = presets.find(|x| x.model() != synth)?.model();
        Some(format!("{} presets do not work on the {}", wrong.name(), synth.name()))
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Ports(ports) => {
                    let had = self.ports.iter().any(|x| x.model.is_some());
                    self.ports = ports;
                    let found = self.ports.iter().find(|x| x.model.is_some()).cloned();
                    if found.is_none() {
                        // Unplugging clears an earlier manual disconnect.
                        self.auto_connect = true;
                    }
                    if let (Some(port), Link::Off, true, false) = (found, &self.link, self.auto_connect, had) {
                        self.connect(Cmd::Connect(port));
                    }
                }
                Event::Connecting => self.link = Link::Connecting,
                Event::Connected { model, firmware } => {
                    self.status = Ok(format!("{} connected", model.name()));
                    self.link = Link::On { model, firmware };
                }
                Event::Disconnected(why) => {
                    self.link = Link::Off;
                    self.slots.clear();
                    self.dev = List::default();
                    self.status = match why {
                        Some(w) => Err(w),
                        None => Ok("Disconnected".into()),
                    };
                    self.dialog = None;
                }
                Event::Slots(slots) => self.slots = slots,
                Event::Progress { label, done, total } => self.busy = Some((label, done, total)),
                Event::LibraryChanged => self.rescan(),
                Event::Finished(result) => {
                    self.busy = None;
                    self.status = result;
                    self.dev.selected.clear();
                }
            }
        }
        while let Ok(picked) = self.picked_rx.try_recv() {
            match picked {
                Picked::Import(files) => self.import(&files),
                Picked::Folder(folder) => {
                    if let Err(e) = library::save_folder(&folder) {
                        self.status = Err(format!("Cannot remember the folder: {e}"));
                    }
                    self.folder = folder;
                    self.lib = List::default();
                    self.rescan();
                }
                Picked::Restore(file) => self.ask_restore(file),
            }
        }
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|f| library::is_syx(f)).collect());
        if !dropped.is_empty() {
            self.import(&dropped);
        }
    }

    fn import(&mut self, files: &[PathBuf]) {
        self.status = match library::import(&self.folder, files) {
            Ok(r) => {
                let mut text = format!("Imported {}", count(r.added));
                if r.duplicates > 0 {
                    text += &format!(". Skipped {} already in the library", r.duplicates);
                }
                if r.unreadable > 0 {
                    text += &format!(". {} had data that is not a Protein or Crema preset", if r.unreadable == 1 { "1 file".into() } else { format!("{} files", r.unreadable) });
                }
                if r.added == 0 && r.unreadable > 0 { Err(text) } else { Ok(text) }
            }
            Err(e) => Err(format!("Import failed: {e}")),
        };
        self.rescan();
    }

    fn pick(&self, ctx: &egui::Context, f: impl FnOnce(rfd::FileDialog) -> Option<Picked> + Send + 'static, start: PathBuf) {
        let (tx, ctx) = (self.picked_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(result) = f(rfd::FileDialog::new().set_directory(start)) {
                let _ = tx.send(result);
                ctx.request_repaint();
            }
        });
    }

    fn ask_restore(&mut self, file: PathBuf) {
        let bank = match std::fs::read(&file) {
            Ok(data) => p::parse_bank(&data),
            Err(e) => {
                self.status = Err(format!("Cannot read the backup: {e}"));
                return;
            }
        };
        let items: Vec<(u16, Preset)> = bank.presets.into_iter().filter_map(|(s, preset)| Some((s?, preset))).collect();
        if items.is_empty() {
            self.status = Err("This file has no slot numbers. Import it into the library, then upload the presets".into());
            return;
        }
        if let Some(why) = self.mismatch(items.iter().map(|(_, x)| x)) {
            self.status = Err(why);
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: "Restore this backup?".into(),
            body: format!("{} will be written back to their original slots, replacing what is there now. Other slots stay as they are.", count(items.len())),
            action: "Restore".into(),
            cmd: Cmd::Write { items, library: self.folder.clone() },
        });
    }

    fn upload(&mut self, start: Option<u16>) {
        let presets: Vec<Preset> = self.lib.selected.iter().filter_map(|i| self.entries.get(*i)).map(|e| e.preset.clone()).collect();
        if presets.is_empty() || !self.connected() {
            return;
        }
        if let Some(why) = self.mismatch(presets.iter()) {
            self.status = Err(why);
            return;
        }
        let Some(targets) = plan_slots(&self.slots, presets.len(), start) else {
            self.status = Err(format!("There is not enough room on the synth for {}", count(presets.len())));
            return;
        };
        let occupied: Vec<&Slot> = targets.iter().map(|s| &self.slots[*s as usize - 1]).filter(|s| s.preset.is_some()).collect();
        let warning = match occupied.as_slice() {
            [] => None,
            [one] => Some(format!("Slot {} holds \"{}\". Uploading replaces it.", one.number, one.preset.as_ref().unwrap().0)),
            many => Some(format!("Uploading to slots {} to {} replaces {}.", targets[0], targets[targets.len() - 1], count(many.len()))),
        };
        let cmd = Cmd::Write { items: targets.into_iter().zip(presets).collect(), library: self.folder.clone() };
        match warning {
            Some(body) => self.dialog = Some(Dialog::Confirm { title: "Replace presets?".into(), body, action: "Replace".into(), cmd }),
            None => self.send(cmd),
        }
    }

    fn selected_slots(&self) -> Vec<u16> {
        self.dev.selected.iter().filter_map(|i| self.slots.get(*i)).filter(|s| s.preset.is_some()).map(|s| s.number).collect()
    }

    fn download(&mut self) {
        let slots = self.selected_slots();
        if !slots.is_empty() {
            self.send(Cmd::Download { slots, library: self.folder.clone() });
        }
    }

    fn move_slot(&mut self, from: u16, to: u16) {
        if from == to {
            return;
        }
        if self.slots[to as usize - 1].preset.is_some() {
            self.dialog = Some(Dialog::Occupied { from, to });
        } else {
            self.send(Cmd::Move { from, to, swap: false, library: self.folder.clone() });
        }
    }

    fn ask_erase(&mut self) {
        let slots = self.selected_slots();
        if slots.is_empty() {
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: format!("Delete {} from the {}?", count(slots.len()), self.model().map_or("synth", Model::name)),
            body: "The slots become empty. The backup made before the first change in this session still holds these sounds if they were on the synth then.".into(),
            action: "Delete".into(),
            cmd: Cmd::Erase { slots, library: self.folder.clone() },
        });
    }

    fn selected_files(&self) -> Vec<Entry> {
        self.lib.selected.iter().filter_map(|i| self.entries.get(*i)).filter(|e| e.bank.is_none()).cloned().collect()
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("Piccalilli").size(20.0).strong().color(MUSTARD));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match &self.link {
                Link::On { model, firmware } => {
                    let text = format!("{} connected, firmware {firmware}", model.name());
                    if ui.add_enabled(self.busy.is_none(), egui::Button::new("Disconnect")).clicked() {
                        self.auto_connect = false;
                        let _ = self.tx.send(Cmd::Disconnect);
                    }
                    ui.label(RichText::new(text).color(MUTED));
                }
                Link::Connecting => {
                    ui.label(RichText::new("Connecting").color(MUTED));
                    ui.spinner();
                }
                Link::Off => {
                    let mut chosen = None;
                    ui.menu_button("Connect", |ui| {
                        for port in &self.ports {
                            let label = port.model.map_or(port.name.clone(), |m| format!("{} ({})", port.name, m.name()));
                            if ui.button(label).clicked() {
                                chosen = Some(port.clone());
                            }
                        }
                        if self.ports.is_empty() {
                            ui.label(RichText::new("No MIDI devices found").color(MUTED));
                        }
                    });
                    ui.label(RichText::new("Not connected").color(MUTED));
                    if let Some(port) = chosen {
                        self.connect(Cmd::Connect(port));
                    }
                }
            });
        });
    }

    fn footer(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| match self.busy {
            Some((label, done, total)) => {
                let text = if total > 1 { format!("{label}, {done} of {total}") } else { label.to_string() };
                ui.label(text);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                    let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                    ui.add(egui::ProgressBar::new(fraction).desired_width(ui.available_width().min(320.0)).fill(MUSTARD));
                });
            }
            None => {
                let (text, color) = match &self.status {
                    Ok(t) => (t, MUTED),
                    Err(t) => (t, ERROR),
                };
                ui.add(egui::Label::new(RichText::new(text).color(color)).truncate());
            }
        });
    }

    fn filters(ui: &mut Ui, list: &mut List, id: &str) {
        ui.horizontal(|ui| {
            let before = (list.filter.clone(), list.category);
            let combo = 130.0;
            let width = ui.available_width() - combo - ui.spacing().item_spacing.x;
            ui.add(egui::TextEdit::singleline(&mut list.filter).hint_text("Search names").desired_width(width - 8.0));
            egui::ComboBox::from_id_salt(id)
                .width(combo)
                .height(420.0)
                .selected_text(list.category.map_or("All categories", p::category_name))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut list.category, None, "All categories");
                    for (i, name) in CATEGORIES.iter().enumerate() {
                        ui.selectable_value(&mut list.category, Some(i as u8), *name);
                    }
                });
            if before != (list.filter.clone(), list.category) {
                list.selected.clear();
                list.anchor = None;
            }
        });
    }

    fn library_pane(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Library").size(16.0).strong());
            ui.label(RichText::new(count(self.entries.len())).color(MUTED));
        });
        ui.add(egui::Label::new(RichText::new(self.folder.display().to_string()).small().color(MUTED)).truncate())
            .on_hover_text(self.folder.display().to_string());
        Self::filters(ui, &mut self.lib, "library_category");
        let ctx = ui.ctx().clone();
        egui::Panel::bottom("library_actions").exact_size(38.0).frame(egui::Frame::NONE).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                if ui.button("Import").clicked() {
                    self.pick(&ctx, |d| d.add_filter("SysEx", &["syx", "SYX"]).pick_files().map(Picked::Import), self.folder.clone());
                }
                if ui.button("Change folder").clicked() {
                    self.pick(&ctx, |d| d.pick_folder().map(Picked::Folder), self.folder.clone());
                }
                if ui.button("Refresh").clicked() {
                    self.rescan();
                }
            });
        });
        let visible: Vec<usize> =
            (0..self.entries.len()).filter(|i| self.lib.matches(&self.entries[*i].name, self.entries[*i].category)).collect();
        let area = ui.available_rect_before_wrap();
        if visible.is_empty() {
            let text = if self.entries.is_empty() {
                "No presets here yet. Import a .syx file, or drag presets across from the synth."
            } else {
                "No presets match this search."
            };
            empty(ui, text);
        } else {
            egui::ScrollArea::vertical().id_salt("library").auto_shrink(false).show_rows(ui, ROW, visible.len(), |ui, range| {
                for i in range {
                    self.library_row(ui, visible[i], &visible);
                }
            });
        }
        let drop = ui.interact(area, ui.scope_id().with("library_drop"), Sense::hover());
        if let Some(Drag::Device(_)) = drop.dnd_hover_payload::<Drag>().as_deref() {
            outline(ui, area);
        }
        if let Some(Drag::Device(_)) = drop.dnd_release_payload::<Drag>().as_deref() {
            self.download();
        }
    }

    fn library_row(&mut self, ui: &mut Ui, id: usize, visible: &[usize]) {
        let e = &self.entries[id];
        // Say which synth a preset is for when the library holds both kinds.
        let mixed = self.entries.iter().any(|x| x.preset.model() != self.entries[0].preset.model());
        let bank = e.bank.as_ref().map(|b| format!("in {b}"));
        let model = mixed.then(|| e.preset.model().name().to_string());
        let detail = [model, bank].into_iter().flatten().collect::<Vec<_>>().join(", ");
        let detail = (!detail.is_empty()).then_some(detail);
        let r = row(ui, self.lib.selected.contains(&id), None, Some((&e.name, e.category)), detail.as_deref());
        self.row_input(&r, Side::Library, id, visible);
        r.dnd_set_drag_payload(Drag::Library);
        r.context_menu(|ui| {
            if ui.add_enabled(self.connected(), egui::Button::new("Upload to empty slots")).clicked() {
                self.upload(None);
            }
            let files = self.selected_files();
            if files.is_empty() {
                ui.label(RichText::new("Import the bank to edit its presets").color(MUTED));
                return;
            }
            if files.len() == 1 && ui.button("Rename").clicked() {
                self.dialog = Some(Dialog::RenameFile(Box::new(files[0].clone()), files[0].name.clone()));
            }
            if let Some(category) = category_menu(ui) {
                let result = files.iter().try_for_each(|e| library::set_category(e, category));
                self.status = match result {
                    Ok(()) => Ok(format!("Changed the category of {}", count(files.len()))),
                    Err(e) => Err(format!("Cannot change the category: {e}")),
                };
                self.rescan();
            }
            if ui.button("Delete").clicked() {
                self.dialog = Some(Dialog::DeleteFiles(files));
            }
        });
    }

    fn row_input(&mut self, r: &egui::Response, side: Side, id: usize, visible: &[usize]) {
        let list = if side == Side::Library { &mut self.lib } else { &mut self.dev };
        if r.clicked() {
            list.click(id, visible, r.ctx.input(|i| i.modifiers));
        }
        if (r.drag_started() || r.secondary_clicked()) && !list.selected.contains(&id) {
            list.click(id, visible, Default::default());
        }
    }

    fn device_pane(&mut self, ui: &mut Ui) {
        let used = self.slots.iter().filter(|s| s.preset.is_some()).count();
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.model().map_or("Synth", Model::name)).size(16.0).strong());
            if self.connected() {
                ui.label(RichText::new(format!("{used} of {SLOTS} slots used")).color(MUTED));
            }
        });
        ui.label(RichText::new(if self.connected() { "Drag a preset to another slot to move it" } else { " " }).small().color(MUTED));
        Self::filters(ui, &mut self.dev, "device_category");
        let ctx = ui.ctx().clone();
        let ready = self.connected() && self.busy.is_none();
        egui::Panel::bottom("device_actions").exact_size(38.0).frame(egui::Frame::NONE).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_enabled_ui(ready, |ui| {
                    if ui.button("Back up all").clicked() {
                        self.send(Cmd::Backup { library: self.folder.clone() });
                    }
                    if ui.button("Restore").clicked() {
                        let backups = library::backup_folder(&self.folder);
                        self.pick(&ctx, |d| d.add_filter("SysEx", &["syx"]).pick_file().map(Picked::Restore), backups);
                    }
                    if ui.button("Refresh").clicked() {
                        self.send(Cmd::Refresh);
                    }
                });
            });
        });
        let area = ui.available_rect_before_wrap();
        if !self.connected() {
            let missing = !self.ports.iter().any(|x| x.model.is_some());
            let text = match self.link {
                Link::Connecting => "Reading the preset list.",
                _ if missing => "Plug in a Protein or Crema with a USB cable. It connects by itself.",
                _ => "The synth is plugged in but not connected.",
            };
            empty(ui, text);
            if matches!(self.link, Link::Off) && missing {
                for (i, model) in Model::ALL.into_iter().enumerate() {
                    let at = area.center() + egui::vec2(0.0, 40.0 + 36.0 * i as f32);
                    let at = Rect::from_center_size(at, egui::vec2(210.0, 28.0));
                    if ui.put(at, egui::Button::new(format!("Try a simulated {}", model.name()))).clicked() {
                        self.connect(Cmd::ConnectSimulator(model));
                    }
                }
            }
            return;
        }
        let visible: Vec<usize> = (0..self.slots.len())
            .filter(|i| match &self.slots[*i].preset {
                Some((name, category)) => self.dev.matches(name, *category),
                None => !self.dev.is_filtering(),
            })
            .collect();
        if visible.is_empty() {
            empty(ui, "No presets match this search.");
            return;
        }
        egui::ScrollArea::vertical().id_salt("device").auto_shrink(false).show_rows(ui, ROW, visible.len(), |ui, range| {
            for i in range {
                self.device_row(ui, visible[i], &visible);
            }
        });
    }

    fn device_row(&mut self, ui: &mut Ui, id: usize, visible: &[usize]) {
        let slot = self.slots[id].clone();
        let preset = slot.preset.as_ref().map(|(n, c)| (n.as_str(), *c));
        let r = row(ui, self.dev.selected.contains(&id), Some(slot.number), preset, None);
        self.row_input(&r, Side::Device, id, visible);
        if slot.preset.is_some() {
            r.dnd_set_drag_payload(Drag::Device(slot.number));
        }
        if r.dnd_hover_payload::<Drag>().is_some() {
            outline(ui, r.rect);
        }
        match r.dnd_release_payload::<Drag>().as_deref() {
            Some(Drag::Library) => self.upload(Some(slot.number)),
            Some(Drag::Device(from)) if self.selected_slots().len() <= 1 => self.move_slot(*from, slot.number),
            Some(Drag::Device(_)) => self.status = Err("Move one preset at a time".into()),
            None => {}
        }
        if slot.preset.is_none() {
            return;
        }
        r.context_menu(|ui| {
            let slots = self.selected_slots();
            if ui.button("Download").clicked() {
                self.download();
            }
            if slots.len() == 1 && ui.button("Rename").clicked() {
                self.dialog = Some(Dialog::RenameSlot(slot.number, slot.preset.clone().unwrap().0));
            }
            if let Some(category) = category_menu(ui) {
                self.send(Cmd::Category { slots, category, library: self.folder.clone() });
            }
            if ui.button("Delete").clicked() {
                self.ask_erase();
            }
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let (mut accept, mut second, mut close) = (false, false, false);
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(20);
        let modal = egui::Modal::new(egui::Id::unique("dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(380.0);
            let title = |ui: &mut Ui, t: &str| {
                ui.label(RichText::new(t).size(17.0).strong());
                ui.add_space(4.0);
            };
            let (action, enabled, other) = match &mut dialog {
                Dialog::Confirm { title: t, body, action, .. } => {
                    title(ui, t);
                    ui.label(body.as_str());
                    (action.clone(), true, None)
                }
                Dialog::DeleteFiles(files) => {
                    title(ui, &format!("Delete {} from the library?", count(files.len())));
                    ui.label("The files move to the Deleted folder inside your library.");
                    ("Delete".into(), true, None)
                }
                Dialog::RenameSlot(_, name) | Dialog::RenameFile(_, name) => {
                    title(ui, "Rename preset");
                    name.retain(|c| (' '..='~').contains(&c));
                    let edit = ui.add(egui::TextEdit::singleline(name).char_limit(NAME_LEN).desired_width(f32::INFINITY));
                    let ok = !name.trim().is_empty();
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && ok {
                        accept = true;
                    } else if !edit.has_focus() {
                        edit.request_focus();
                    }
                    ("Rename".into(), ok, None)
                }
                Dialog::Occupied { from, to } => {
                    let name = |s: u16| self.slots.get(s as usize - 1).and_then(|x| x.preset.as_ref()).map_or("", |x| &x.0);
                    title(ui, &format!("Slot {to} is in use"));
                    ui.label(format!("Slot {to} holds \"{}\". Swap it with \"{}\", or replace it?", name(*to), name(*from)));
                    ("Swap".into(), true, Some("Replace"))
                }
            };
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let main = egui::Button::new(RichText::new(action).color(BG).strong()).fill(MUSTARD);
                accept |= ui.add_enabled(enabled, main).clicked();
                if let Some(label) = other {
                    second = ui.button(label).clicked();
                }
                close = ui.button("Cancel").clicked();
            });
        });
        if accept || second {
            let library = self.folder.clone();
            match dialog {
                Dialog::Confirm { cmd, .. } => self.send(cmd),
                Dialog::Occupied { from, to } => self.send(Cmd::Move { from, to, swap: accept, library }),
                Dialog::RenameSlot(slot, name) => self.send(Cmd::Rename { slot, name: name.trim().into(), library }),
                Dialog::RenameFile(entry, name) => {
                    let name = name.trim();
                    if name != entry.name {
                        self.status = library::rename(&entry, name)
                            .map(|_| format!("Renamed {} to {name}", entry.name))
                            .map_err(|e| format!("Cannot rename the file: {e}"));
                        self.rescan();
                    }
                }
                Dialog::DeleteFiles(files) => {
                    self.status = files
                        .iter()
                        .try_for_each(library::delete)
                        .map(|_| format!("Moved {} to the Deleted folder", count(files.len())))
                        .map_err(|e| format!("Cannot delete the file: {e}"));
                    self.lib.selected.clear();
                    self.rescan();
                }
            }
        } else if !close && !modal.should_close() {
            self.dialog = Some(dialog);
        }
    }

    fn drag_label(&self, ctx: &egui::Context) {
        let Some(drag) = egui::DragAndDrop::payload::<Drag>(ctx) else { return };
        let Some(at) = ctx.pointer_interact_pos() else { return };
        let text = match *drag {
            Drag::Library => count(self.lib.selected.len()),
            Drag::Device(_) => count(self.selected_slots().len()),
        };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("drag")));
        let galley = painter.layout_no_wrap(text, FontId::proportional(14.0), BG);
        let rect = Rect::from_min_size(at + egui::vec2(14.0, 10.0), galley.size() + egui::vec2(16.0, 8.0));
        painter.rect_filled(rect, 4.0, MUSTARD);
        painter.galley(rect.min + egui::vec2(8.0, 4.0), galley, BG);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        let bar = egui::Frame::NONE.fill(BG).inner_margin(egui::Margin::symmetric(16, 6));
        egui::Panel::top("header").exact_size(52.0).frame(bar).show(ui, |ui| self.header(ui));
        egui::Panel::bottom("footer").exact_size(42.0).frame(bar).show(ui, |ui| self.footer(ui));
        let pane = egui::Frame::NONE.fill(PANE).inner_margin(egui::Margin::symmetric(14, 10));
        let rail = 124.0;
        let width = (ui.available_width() - rail) / 2.0;
        egui::Panel::left("library").exact_size(width).resizable(false).frame(pane).show(ui, |ui| self.library_pane(ui));
        egui::Panel::right("device").exact_size(width).resizable(false).frame(pane).show(ui, |ui| self.device_pane(ui));
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(BG)).show(ui, |ui| {
            let free = self.connected() && self.busy.is_none();
            let mid = ui.max_rect().center();
            let size = egui::vec2(104.0, 36.0);
            for (dy, label, hint, enabled, up) in [
                (-23.0, "Upload", "Copy the selected library presets to empty slots", free && !self.lib.selected.is_empty(), true),
                (23.0, "Download", "Copy the selected synth presets to the library", free && !self.selected_slots().is_empty(), false),
            ] {
                let rect = Rect::from_center_size(mid + egui::vec2(0.0, dy), size);
                let text = RichText::new(label).strong();
                let button = if enabled { egui::Button::new(text.color(BG)).fill(MUSTARD) } else { egui::Button::new(text) };
                let clicked = ui.scope(|ui| {
                    if !enabled {
                        ui.disable();
                    }
                    ui.put(rect, button).on_hover_text(hint).clicked()
                });
                if clicked.inner {
                    if up { self.upload(None) } else { self.download() }
                }
            }
        });
        if self.dialog.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.lib.selected.clear();
            self.dev.selected.clear();
        }
        self.dialogs(&ctx);
        self.drag_label(&ctx);
    }
}

fn category_menu(ui: &mut Ui) -> Option<u8> {
    let mut chosen = None;
    ui.menu_button("Category", |ui| {
        for (i, name) in CATEGORIES.iter().enumerate() {
            if ui.button(*name).clicked() {
                chosen = Some(i as u8);
            }
        }
    });
    chosen
}

fn row(ui: &mut Ui, selected: bool, slot: Option<u16>, preset: Option<(&str, u8)>, detail: Option<&str>) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(rect, 3.0, SELECTED);
    } else if r.hovered() {
        painter.rect_filled(rect, 3.0, HOVER);
    }
    let y = rect.center().y;
    let mut x = rect.left() + 8.0;
    if let Some(n) = slot {
        painter.text(egui::pos2(x, y), Align2::LEFT_CENTER, format!("{n:03}"), FontId::monospace(13.0), MUTED);
        x += 40.0;
    }
    let Some((name, category)) = preset else {
        painter.text(egui::pos2(x, y), Align2::LEFT_CENTER, "Empty", FontId::proportional(14.0), Color32::from_rgb(0x84, 0x89, 0x7C));
        return r;
    };
    let right = painter.text(rect.right_center() - egui::vec2(10.0, 0.0), Align2::RIGHT_CENTER, p::category_name(category), FontId::proportional(13.0), MUTED);
    let clip = Rect::from_min_max(rect.min, egui::pos2(right.left() - 8.0, rect.bottom()));
    let painter = ui.painter_at(clip);
    let end = painter.text(egui::pos2(x, y), Align2::LEFT_CENTER, name, FontId::proportional(14.5), TEXT);
    if let Some(d) = detail {
        painter.text(egui::pos2(end.right() + 10.0, y), Align2::LEFT_CENTER, d, FontId::proportional(12.5), MUTED);
    }
    r
}

fn outline(ui: &Ui, rect: Rect) {
    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.5, MUSTARD), StrokeKind::Inside);
}

fn empty(ui: &mut Ui, text: &str) {
    let area = ui.available_rect_before_wrap();
    let galley = ui.painter().layout(text.into(), FontId::proportional(14.5), MUTED, (area.width() - 40.0).min(300.0));
    let at = Align2::CENTER_CENTER.align_size_within_rect(galley.size(), area).min - egui::vec2(0.0, 10.0);
    ui.painter().galley(at, galley, MUTED);
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = PANE;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.extreme_bg_color = BG;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = SELECTED;
        v.selection.stroke = Stroke::new(1.0, MUSTARD);
        for (w, fill) in [(&mut v.widgets.inactive, BUTTON), (&mut v.widgets.hovered, LINE), (&mut v.widgets.active, SELECTED), (&mut v.widgets.open, LINE)] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.corner_radius = 4.0.into();
        }
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(12.0, 5.0);
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Small, FontId::proportional(12.5));
        s.interaction.selectable_labels = false;
    });
}
