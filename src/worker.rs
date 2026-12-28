//! Runs every exchange with the synth on its own thread.

use crate::device::{self, Error, Port, Session};
use crate::library;
use crate::protocol::{build_bank, Model, Preset, Slot, SLOTS};
use crate::sim;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub enum Cmd {
    Connect(Port),
    ConnectSimulator(Model),
    Disconnect,
    Refresh,
    Write { items: Vec<(u16, Preset)>, library: PathBuf },
    Download { slots: Vec<u16>, library: PathBuf },
    Rename { slot: u16, name: String, library: PathBuf },
    Category { slots: Vec<u16>, category: u8, library: PathBuf },
    Erase { slots: Vec<u16>, library: PathBuf },
    Move { from: u16, to: u16, swap: bool, library: PathBuf },
    Backup { library: PathBuf },
}

#[derive(Debug)]
pub enum Event {
    Ports(Vec<Port>),
    Connecting,
    Connected { model: Model, firmware: String },
    Disconnected(Option<String>),
    Slots(Vec<Slot>),
    Progress { label: &'static str, done: usize, total: usize },
    LibraryChanged,
    Finished(Result<String, String>),
}

struct Worker {
    tx: Sender<Event>,
    wake: Box<dyn Fn() + Send>,
    session: Option<Session>,
    slots: Vec<Slot>,
    backed_up: bool,
    cancel: Arc<AtomicBool>,
}

pub fn run(rx: Receiver<Cmd>, tx: Sender<Event>, cancel: Arc<AtomicBool>, wake: Box<dyn Fn() + Send>) {
    let mut w = Worker { tx, wake, session: None, slots: vec![], backed_up: false, cancel };
    let mut ports: Option<Vec<Port>> = None;
    let mut last_scan = Instant::now() - Duration::from_secs(9);
    loop {
        if last_scan.elapsed() > Duration::from_secs(1) {
            last_scan = Instant::now();
            let now = device::list_ports();
            if ports.as_ref() != Some(&now) {
                w.emit(Event::Ports(now.clone()));
                ports = Some(now);
            }
            if let Some(Err(e)) = w.session.as_mut().map(|s| s.check_alive()) {
                w.drop_session(Some(e.to_string()));
            }
        }
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(cmd) => {
                w.cancel.store(false, Ordering::Relaxed);
                w.handle(cmd);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn plural(n: usize) -> String {
    if n == 1 { "1 preset".into() } else { format!("{n} presets") }
}

type Outcome = Result<String, String>;

impl Worker {
    fn emit(&self, e: Event) {
        let _ = self.tx.send(e);
        (self.wake)();
    }

    fn progress(&self, label: &'static str, done: usize, total: usize) {
        self.emit(Event::Progress { label, done, total });
    }

    fn drop_session(&mut self, why: Option<String>) {
        self.session = None;
        self.slots.clear();
        self.backed_up = false;
        self.emit(Event::Disconnected(why));
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Connect(port) => self.connect(device::open_port(&port), port.model),
            Cmd::ConnectSimulator(model) => {
                self.connect(Ok(sim::spawn(model, sim::demo_memory(model), Default::default())), Some(model))
            },
            Cmd::Disconnect => self.drop_session(None),
            other => {
                let outcome = if self.session.is_none() {
                    Err("Connect a synth first".into())
                } else {
                    self.transfer(other)
                };
                self.emit(Event::Finished(outcome));
            }
        }
    }

    fn connect(&mut self, fd: Result<std::os::fd::OwnedFd, Error>, model: Option<Model>) {
        self.session = None;
        self.backed_up = false;
        self.emit(Event::Connecting);
        let result = fd.and_then(|fd| Session::connect(fd, model, self.cancel.clone(), None)).and_then(|mut s| {
            let slots = s.read_names()?;
            Ok((s, slots))
        });
        match result {
            Ok((s, slots)) => {
                self.emit(Event::Connected { model: s.model, firmware: s.firmware.clone() });
                self.session = Some(s);
                self.slots = slots;
                self.emit(Event::Slots(self.slots.clone()));
            }
            Err(e) => self.drop_session(Some(e.to_string())),
        }
    }

    fn transfer(&mut self, cmd: Cmd) -> Outcome {
        let result = self.run_transfer(cmd);
        match result {
            Ok(text) => Ok(text),
            Err((Error::Disconnected, context)) => {
                self.drop_session(None);
                Err(format!("{}{context}", Error::Disconnected))
            }
            Err((e, context)) => Err(format!("{e}{context}")),
        }
    }

    fn session(&mut self) -> &mut Session {
        self.session.as_mut().expect("checked by handle")
    }

    fn slot_name(&self, slot: u16) -> Option<&str> {
        self.slots.get(slot as usize - 1)?.preset.as_ref().map(|(n, _)| n.as_str())
    }

    fn read(&mut self, slot: u16) -> Result<Preset, Error> {
        let name = self.slot_name(slot).unwrap_or_default().to_string();
        self.session().read_preset(slot, &name)
    }

    fn set_slot(&mut self, slot: u16, preset: Option<&Preset>) {
        self.slots[slot as usize - 1].preset = preset.map(|p| (p.name(), p.category()));
        self.emit(Event::Slots(self.slots.clone()));
    }

    fn backup(&mut self, library: &Path) -> Result<PathBuf, (Error, String)> {
        let filled: Vec<u16> = self.slots.iter().filter(|s| s.preset.is_some()).map(|s| s.number).collect();
        let mut presets = Vec::new();
        for (i, slot) in filled.iter().enumerate() {
            self.progress("Backing up the synth", i, filled.len());
            let preset = self.read(*slot).map_err(|e| (e, format!(". The backup stopped at slot {slot} and nothing was changed")))?;
            presets.push((Some(*slot), preset));
        }
        let stem = format!("{} {}", self.session().model.name(), chrono::Local::now().format("%Y-%m-%d %H.%M.%S"));
        let path = library::save_new(&library::backup_folder(library), &stem, &build_bank(&presets))
            .map_err(|e| (Error::Open(format!("Cannot save the backup: {e}")), String::new()))?;
        self.backed_up = true;
        self.emit(Event::LibraryChanged);
        Ok(path)
    }

    /// Nothing is written to the synth until a full backup exists on disk.
    fn ensure_backup(&mut self, library: &Path) -> Result<(), (Error, String)> {
        if !self.backed_up && self.slots.iter().any(|s| s.preset.is_some()) {
            self.backup(library)?;
        }
        Ok(())
    }

    fn run_transfer(&mut self, cmd: Cmd) -> Result<String, (Error, String)> {
        let plain = |e: Error| (e, String::new());
        match cmd {
            Cmd::Refresh => {
                self.slots = self.session().read_names().map_err(plain)?;
                self.emit(Event::Slots(self.slots.clone()));
                Ok("Preset list refreshed".into())
            }
            Cmd::Backup { library } => {
                let path = self.backup(&library)?;
                Ok(format!("Backup saved to {}", path.display()))
            }
            Cmd::Download { slots, library } => {
                let total = slots.len();
                for (i, slot) in slots.iter().enumerate() {
                    self.progress("Downloading", i, total);
                    let context = || format!(". Downloaded {} of {total}", i);
                    let preset = self.read(*slot).map_err(|e| (e, context()))?;
                    library::save_new(&library, &preset.name(), &preset.to_bytes())
                        .map_err(|e| (Error::Open(format!("Cannot save the preset: {e}")), context()))?;
                    self.emit(Event::LibraryChanged);
                }
                Ok(format!("Downloaded {}", plural(total)))
            }
            Cmd::Write { items, library } => {
                for (_, preset) in &items {
                    self.session().check_model(preset).map_err(|e| (e, ". Nothing was changed".into()))?;
                }
                self.ensure_backup(&library)?;
                let total = items.len();
                for (i, (slot, preset)) in items.iter().enumerate() {
                    self.progress("Uploading", i, total);
                    self.session().write_preset(*slot, preset).map_err(|e| (e, format!(". Uploaded {i} of {total}")))?;
                    self.set_slot(*slot, Some(preset));
                }
                Ok(format!("Uploaded {}", plural(total)))
            }
            Cmd::Erase { slots, library } => {
                self.ensure_backup(&library)?;
                let total = slots.len();
                for (i, slot) in slots.iter().enumerate() {
                    self.progress("Deleting", i, total);
                    self.session().erase(*slot).map_err(|e| (e, format!(". Deleted {i} of {total}")))?;
                    self.set_slot(*slot, None);
                }
                Ok(format!("Deleted {} from the {}", plural(total), self.session().model.name()))
            }
            Cmd::Rename { slot, name, library } => {
                self.ensure_backup(&library)?;
                self.edit(slot, |p| p.set_name(&name)).map_err(plain)?;
                Ok(format!("Renamed slot {slot} to {name}"))
            }
            Cmd::Category { slots, category, library } => {
                self.ensure_backup(&library)?;
                let total = slots.len();
                for (i, slot) in slots.iter().enumerate() {
                    self.progress("Changing category", i, total);
                    self.edit(*slot, |p| p.set_category(category)).map_err(|e| (e, format!(". Changed {i} of {total}")))?;
                }
                Ok(format!("Changed the category of {}", plural(total)))
            }
            Cmd::Move { from, to, swap, library } => {
                self.ensure_backup(&library)?;
                self.progress("Moving", 0, 1);
                let source = self.read(from).map_err(plain)?;
                let displaced = if swap { Some(self.read(to).map_err(plain)?) } else { None };
                self.session().write_preset(to, &source).map_err(plain)?;
                self.set_slot(to, Some(&source));
                // Read the copy back before touching the original.
                let copy = self.read(to).map_err(|e| (e, format!(". The original is still in slot {from}")))?;
                if copy.name() != source.name() {
                    return Err((Error::BadReply("checking the copy"), format!(". The original is still in slot {from}")));
                }
                let second = match &displaced {
                    Some(other) => self.session().write_preset(from, other),
                    None => self.session().erase(from),
                };
                second.map_err(|e| (e, format!(". Slot {to} was written, but slot {from} still holds the original")))?;
                self.set_slot(from, displaced.as_ref());
                Ok(if swap { format!("Swapped slots {from} and {to}") } else { format!("Moved slot {from} to {to}") })
            }
            Cmd::Connect(_) | Cmd::ConnectSimulator(_) | Cmd::Disconnect => unreachable!("handled earlier"),
        }
    }

    fn edit(&mut self, slot: u16, change: impl FnOnce(&mut Preset)) -> Result<(), Error> {
        let mut preset = self.read(slot)?;
        change(&mut preset);
        self.session().write_preset(slot, &preset)?;
        self.set_slot(slot, Some(&preset));
        Ok(())
    }
}

/// Choose slots for `count` presets: runs on from `start`, or fills empty slots.
pub fn plan_slots(slots: &[Slot], count: usize, start: Option<u16>) -> Option<Vec<u16>> {
    let picked: Vec<u16> = match start {
        Some(s) => (s..=SLOTS).take(count).collect(),
        None => slots.iter().filter(|s| s.preset.is_none()).map(|s| s.number).take(count).collect(),
    };
    (picked.len() == count).then_some(picked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{demo_preset, parse_bank, sample};
    use crate::sim::{Faults, Memory};
    use std::fs;
    use std::sync::mpsc::channel;

    struct Rig {
        w: Worker,
        rx: Receiver<Event>,
        mem: Memory,
        dir: PathBuf,
    }

    fn rig(tag: &str, faults: Faults) -> Rig {
        rig_for(Model::Protein, tag, faults)
    }

    fn rig_for(model: Model, tag: &str, faults: Faults) -> Rig {
        let mem = sim::demo_memory(model);
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = Session::connect(sim::spawn(model, mem.clone(), faults), None, cancel.clone(), Some(Duration::from_millis(150))).unwrap();
        let slots = s.read_names().unwrap();
        let dir = std::env::temp_dir().join(format!("piccalilli-w-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Rig { w: Worker { tx, wake: Box::new(|| {}), session: Some(s), slots, backed_up: false, cancel }, rx, mem, dir }
    }

    impl Rig {
        fn go(&mut self, cmd: Cmd) -> Outcome {
            self.w.transfer(cmd)
        }
        fn backups(&self) -> Vec<PathBuf> {
            fs::read_dir(self.dir.join("Backups")).into_iter().flatten().flatten().map(|e| e.path()).collect()
        }
        fn name(&self, slot: u16) -> Option<String> {
            self.mem.lock().unwrap().get(&slot).map(|p| p.name())
        }
    }

    #[test]
    fn first_write_makes_one_complete_backup() {
        let mut r = rig("backup", Faults::default());
        let before = r.mem.lock().unwrap().clone();
        let library = r.dir.clone();
        r.go(Cmd::Write { items: vec![(1, sample("New", 3))], library: library.clone() }).unwrap();
        r.go(Cmd::Erase { slots: vec![2], library }).unwrap();
        assert_eq!(r.name(1).as_deref(), Some("New"));
        assert_eq!(r.name(2), None);
        let files = r.backups();
        assert_eq!(files.len(), 1);
        let bank = parse_bank(&fs::read(&files[0]).unwrap());
        assert_eq!(bank.presets.len(), before.len());
        for (slot, p) in bank.presets {
            assert!(before[&slot.unwrap()].same_sound(&p));
        }
        assert!(r.rx.try_iter().any(|e| matches!(e, Event::Progress { .. })));
        fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn rename_category_move_swap_download() {
        let mut r = rig("edit", Faults::default());
        let library = r.dir.clone();
        r.go(Cmd::Rename { slot: 1, name: "Renamed".into(), library: library.clone() }).unwrap();
        r.go(Cmd::Category { slots: vec![1], category: 9, library: library.clone() }).unwrap();
        r.go(Cmd::Move { from: 1, to: 300, swap: false, library: library.clone() }).unwrap();
        assert_eq!((r.name(1), r.name(300).as_deref()), (None, Some("Renamed")));
        r.go(Cmd::Move { from: 300, to: 2, swap: true, library: library.clone() }).unwrap();
        assert_eq!((r.name(300).as_deref(), r.name(2).as_deref()), (Some("Low Tide"), Some("Renamed")));
        r.go(Cmd::Download { slots: vec![2], library: library.clone() }).unwrap();
        let e = library::scan(&library);
        assert_eq!((e[0].name.as_str(), e[0].category), ("Renamed", 9));
        fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn crema_round_trip() {
        let mut r = rig_for(Model::Crema, "crema", Faults::default());
        assert_eq!(r.w.session().model, Model::Crema);
        let library = r.dir.clone();
        r.go(Cmd::Rename { slot: 1, name: "Foam".into(), library: library.clone() }).unwrap();
        r.go(Cmd::Download { slots: vec![1], library: library.clone() }).unwrap();
        let entry = library::scan(&library).remove(0);
        assert_eq!((entry.name.as_str(), entry.preset.model()), ("Foam", Model::Crema));
        r.go(Cmd::Write { items: vec![(200, entry.preset)], library }).unwrap();
        assert_eq!(r.name(200).as_deref(), Some("Foam"));
        let backups = r.backups();
        assert!(backups[0].file_name().unwrap().to_string_lossy().starts_with("Crema "));
        fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn presets_never_go_to_the_wrong_synth() {
        for (synth, other) in [(Model::Protein, Model::Crema), (Model::Crema, Model::Protein)] {
            let mut r = rig_for(synth, "wrong", Faults::default());
            let before = r.mem.lock().unwrap().clone();
            let items = vec![(1, demo_preset(synth, "ok", 1)), (2, demo_preset(other, "wrong", 1))];
            let err = r.go(Cmd::Write { items, library: r.dir.clone() }).unwrap_err();
            assert!(err.contains("do not work on") && err.contains("Nothing was changed"), "{err}");
            assert!(r.w.session().write_preset(2, &demo_preset(other, "wrong", 1)).is_err());
            assert_eq!(*r.mem.lock().unwrap(), before);
        }
    }

    #[test]
    fn a_known_usb_id_only_talks_to_that_synth() {
        let fd = sim::spawn(Model::Crema, sim::demo_memory(Model::Crema), Faults::default());
        let wait = Some(Duration::from_millis(50));
        assert!(Session::connect(fd, Some(Model::Protein), Default::default(), wait).is_err());
    }

    #[test]
    fn survives_lost_messages() {
        let mut r = rig("lossy", Faults { drop_every: Some(4), ..Default::default() });
        let library = r.dir.clone();
        let p = sample("Lossy", 3);
        r.go(Cmd::Write { items: vec![(50, p.clone())], library }).unwrap();
        assert!(r.mem.lock().unwrap()[&50].same_sound(&p));
        fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn refused_write_keeps_the_source_of_a_move() {
        let mut r = rig("refuse", Faults { refuse: Some(5), ..Default::default() });
        let library = r.dir.clone();
        let err = r.go(Cmd::Move { from: 1, to: 300, swap: false, library }).unwrap_err();
        assert!(err.contains("code 5"), "{err}");
        assert_eq!(r.name(1).as_deref(), Some("Glass Harbour"));
        assert!(r.w.slots[0].preset.is_some());
        fs::remove_dir_all(&r.dir).unwrap();
    }

    #[test]
    fn failed_backup_blocks_the_write() {
        // The connection drops part way through the backup.
        let mut r = rig("unplug", Faults { unplug_after: Some(10), ..Default::default() });
        let before = r.mem.lock().unwrap().clone();
        let library = r.dir.clone();
        let err = r.go(Cmd::Erase { slots: vec![1], library }).unwrap_err();
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(*r.mem.lock().unwrap(), before);
        assert!(r.backups().is_empty() && r.w.session.is_none());
    }

    #[test]
    fn slot_planning() {
        let r = rig("plan", Faults::default());
        assert_eq!(plan_slots(&r.w.slots, 3, None), Some(vec![15, 16, 17]));
        assert_eq!(plan_slots(&r.w.slots, 2, Some(359)), Some(vec![359, 360]));
        assert_eq!(plan_slots(&r.w.slots, 3, Some(359)), None);
    }
}
