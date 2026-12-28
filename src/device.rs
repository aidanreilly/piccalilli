//! Finds the synth and exchanges messages with it through the kernel raw MIDI device.

use crate::protocol::{self as p, cmd, Model, Preset, Slot, SLOTS};
use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const ATTEMPTS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub path: PathBuf,
    pub name: String,
    /// None for devices with an unknown USB ID, such as MIDI adapters.
    pub model: Option<Model>,
}

pub fn list_ports() -> Vec<Port> {
    let mut ports: Vec<Port> = fs::read_dir("/dev/snd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let (card, dev) = file.strip_prefix("midiC")?.split_once('D')?;
            let proc_dir = PathBuf::from(format!("/proc/asound/card{card}"));
            let read = |f: &str| fs::read_to_string(proc_dir.join(f)).unwrap_or_default();
            let info = read(&format!("midi{dev}"));
            let name = info.lines().next().filter(|l| !l.trim().is_empty()).map(|l| l.trim().to_string());
            Some(Port {
                path: e.path(),
                name: name.unwrap_or_else(|| read("id").trim().to_string()),
                model: Model::ALL.into_iter().find(|m| read("usbid").trim() == m.usb_id()),
            })
        })
        .collect();
    ports.sort_by(|a, b| b.model.is_some().cmp(&a.model.is_some()).then(a.path.cmp(&b.path)));
    ports
}

#[derive(Debug)]
pub enum Error {
    Open(String),
    Disconnected,
    Timeout(&'static str),
    Rejected(u16),
    BadReply(&'static str),
    WrongSynth { preset: Model, synth: Model },
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Open(why) => write!(f, "{why}"),
            Error::Disconnected => write!(f, "The synth was disconnected"),
            Error::Timeout(what) => write!(f, "No reply from the synth while {what}"),
            Error::Rejected(code) => write!(f, "The synth refused the change (code {code})"),
            Error::BadReply(what) => write!(f, "The synth sent an unexpected reply while {what}"),
            Error::WrongSynth { preset, synth } => {
                write!(f, "{} presets do not work on the {}", preset.name(), synth.name())
            }
            Error::Cancelled => write!(f, "Cancelled"),
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

pub fn open_port(port: &Port) -> Result<OwnedFd> {
    let file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&port.path)
        .map_err(|e| {
            Error::Open(match (e.kind(), e.raw_os_error()) {
                (_, Some(libc::EBUSY | libc::EAGAIN)) => {
                    "Another program is using the synth. Close it, then connect again".into()
                }
                (ErrorKind::PermissionDenied, _) => {
                    format!("No permission to open {}. Add your user to the audio group", port.path.display())
                }
                _ => format!("Cannot open {}: {e}", port.path.display()),
            })
        })?;
    Ok(file.into())
}

pub struct Session {
    io: File,
    pub model: Model,
    /// Messages from other models are ignored.
    listen_to: Vec<Model>,
    pub device_id: u8,
    pub firmware: String,
    seq: u8,
    partial: Vec<u8>,
    inbox: VecDeque<Vec<u8>>,
    cancel: Arc<AtomicBool>,
    pub reply_timeout: Duration,
}

impl Session {
    /// Without a `model`, ask for each one and use the first that answers.
    pub fn connect(fd: OwnedFd, model: Option<Model>, cancel: Arc<AtomicBool>, reply_timeout: Option<Duration>) -> Result<Self> {
        let mut s = Self {
            io: fd.into(),
            model: model.unwrap_or(Model::Protein),
            listen_to: model.map_or(Model::ALL.to_vec(), |m| vec![m]),
            device_id: 0,
            firmware: String::new(),
            seq: 0,
            partial: Vec::new(),
            inbox: VecDeque::new(),
            cancel,
            reply_timeout: reply_timeout.unwrap_or(REPLY_TIMEOUT),
        };
        s.drain(Duration::from_millis(50))?;
        for attempt in 1.. {
            let seq = s.next_seq();
            for model in s.listen_to.clone() {
                s.send(&p::message(model, p::BROADCAST, cmd::VERSION_REQUEST, seq, &[]))?;
            }
            match s.wait_for(cmd::VERSION, true, "connecting") {
                Ok(m) if m.len() >= 20 => {
                    s.model = p::model_of(&m).ok_or(Error::BadReply("connecting"))?;
                    s.listen_to = vec![s.model];
                    s.inbox.clear();
                    s.device_id = m[3];
                    s.firmware = p::read_name(&m[6..18]);
                    break;
                }
                Ok(_) => return Err(Error::BadReply("connecting")),
                Err(Error::Timeout(_)) if attempt < ATTEMPTS => {}
                Err(e) => return Err(e),
            }
        }
        Ok(s)
    }

    fn next_seq(&mut self) -> u8 {
        self.seq = (self.seq + 1) & 0x7F;
        self.seq
    }

    fn poll(&self, events: i16, timeout: Duration) -> Result<bool> {
        let mut fd = libc::pollfd { fd: self.io.as_raw_fd(), events, revents: 0 };
        // SAFETY: `fd` is one valid pollfd that outlives the call.
        let n = unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as i32) };
        if n > 0 && fd.revents & events == 0 {
            return Err(Error::Disconnected);
        }
        Ok(n > 0)
    }

    fn send(&mut self, msg: &[u8]) -> Result<()> {
        let mut rest = msg;
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while !rest.is_empty() {
            match self.io.write(rest) {
                Ok(0) => return Err(Error::Disconnected),
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        return Err(Error::Timeout("sending data"));
                    }
                    self.poll(libc::POLLOUT, Duration::from_millis(100))?;
                }
                Err(_) => return Err(Error::Disconnected),
            }
        }
        Ok(())
    }

    /// Read whatever arrives within `timeout` and collect complete messages.
    fn pump(&mut self, timeout: Duration) -> Result<bool> {
        if !self.poll(libc::POLLIN, timeout)? {
            return Ok(false);
        }
        let mut buf = [0u8; 4096];
        match self.io.read(&mut buf) {
            Ok(0) => Err(Error::Disconnected),
            Ok(n) => {
                for &b in &buf[..n] {
                    match b {
                        0xF8..=0xFF => {} // Clock and active sensing can appear inside SysEx.
                        0xF0 => self.partial = vec![b],
                        0xF7 if !self.partial.is_empty() => {
                            self.partial.push(b);
                            let m = std::mem::take(&mut self.partial);
                            if p::model_of(&m).is_some_and(|x| self.listen_to.contains(&x)) {
                                self.inbox.push_back(m);
                            }
                        }
                        0x80..=0xF7 => self.partial.clear(),
                        _ if !self.partial.is_empty() && self.partial.len() < 65536 => self.partial.push(b),
                        _ => {}
                    }
                }
                Ok(true)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(true),
            Err(_) => Err(Error::Disconnected),
        }
    }

    /// Discard late replies until the line has been quiet for `quiet`.
    fn drain(&mut self, quiet: Duration) -> Result<()> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while Instant::now() < deadline && self.pump(quiet)? {}
        self.inbox.clear();
        self.partial.clear();
        Ok(())
    }

    fn wait_for(&mut self, command: u8, any_device: bool, doing: &'static str) -> Result<Vec<u8>> {
        let deadline = Instant::now() + self.reply_timeout;
        loop {
            while let Some(m) = self.inbox.pop_front() {
                if m[4] == command && (any_device || m[3] == self.device_id) {
                    return Ok(m);
                }
            }
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout(doing));
            }
            self.pump(left.min(Duration::from_millis(100)))?;
        }
    }

    /// Notice an unplugged cable while nothing else is happening.
    pub fn check_alive(&mut self) -> Result<()> {
        while self.pump(Duration::ZERO)? {}
        self.inbox.clear();
        Ok(())
    }

    fn retry<T>(&mut self, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<T> {
        let mut attempt = 1;
        loop {
            match f(self) {
                Err(Error::Timeout(_) | Error::BadReply(_)) if attempt < ATTEMPTS => {
                    attempt += 1;
                    self.drain(Duration::from_millis(200))?;
                }
                other => return other,
            }
        }
    }

    pub fn read_names(&mut self) -> Result<Vec<Slot>> {
        const DOING: &str = "listing presets";
        self.retry(|s| {
            let seq = s.next_seq();
            let [hi, lo] = p::slot_bytes(1);
            let count = [(SLOTS >> 7) as u8, (SLOTS & 0x7F) as u8];
            s.send(&p::message(s.model, s.device_id, cmd::NAMES_REQUEST, seq, &[hi, lo, count[0], count[1]]))?;
            let mut slots: Vec<Slot> = Vec::new();
            for expected in 1u8.. {
                let part = p::parse_names(&s.wait_for(cmd::NAMES, false, DOING)?).ok_or(Error::BadReply(DOING))?;
                if part.part != expected || part.slots[0].number as usize != slots.len() + 1 {
                    return Err(Error::BadReply(DOING));
                }
                slots.extend(part.slots);
                if part.part >= part.total {
                    break;
                }
            }
            if slots.len() == SLOTS as usize { Ok(slots) } else { Err(Error::BadReply(DOING)) }
        })
    }

    /// Read one preset. `expected_name` comes from the slot list. Dump replies do not
    /// carry a slot number, so a name that differs could be a late reply for another slot.
    pub fn read_preset(&mut self, slot: u16, expected_name: &str) -> Result<Preset> {
        const DOING: &str = "reading a preset";
        let mut previous: Option<Preset> = None;
        self.retry(|s| {
            let seq = s.next_seq();
            s.send(&p::message(s.model, s.device_id, cmd::DUMP_REQUEST, seq, &p::slot_bytes(slot)))?;
            let mut parts: Vec<Vec<u8>> = Vec::new();
            loop {
                let m = s.wait_for(cmd::DUMP, false, DOING)?;
                if m.len() < 10 || m[7] as usize != parts.len() + 1 {
                    return Err(Error::BadReply(DOING));
                }
                let last = m[7] >= m[6];
                parts.push(m);
                if last {
                    break;
                }
            }
            let preset = Preset::from_parts(parts).ok_or(Error::BadReply(DOING))?;
            if preset.name() == expected_name || previous.as_ref().is_some_and(|q| q.same_sound(&preset)) {
                return Ok(preset);
            }
            previous = Some(preset);
            Err(Error::BadReply(DOING))
        })
    }

    fn send_and_confirm(&mut self, msg: &[u8]) -> Result<()> {
        let seq = msg[5];
        let mut last = Error::Timeout("saving");
        for _ in 0..ATTEMPTS {
            self.send(msg)?;
            loop {
                match self.wait_for(cmd::ACK, false, "saving") {
                    Ok(m) if m.len() < 10 || m[5] != seq => continue,
                    Ok(m) => match (m[6] as u16) << 7 | m[7] as u16 {
                        0 => return Ok(()),
                        code => last = Error::Rejected(code),
                    },
                    Err(e @ Error::Timeout(_)) => last = e,
                    Err(e) => return Err(e),
                }
                break;
            }
        }
        Err(last)
    }

    /// Run a write to completion even if Cancel is pressed, so a preset is never half sent.
    fn uninterrupted<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let real = std::mem::replace(&mut self.cancel, Arc::new(AtomicBool::new(false)));
        let result = f(self);
        self.cancel = real;
        result
    }

    /// The sound formats differ, so a preset must only ever go to the model it came from.
    pub fn check_model(&self, preset: &Preset) -> Result<()> {
        if preset.model() == self.model {
            return Ok(());
        }
        Err(Error::WrongSynth { preset: preset.model(), synth: self.model })
    }

    pub fn write_preset(&mut self, slot: u16, preset: &Preset) -> Result<()> {
        self.check_model(preset)?;
        self.uninterrupted(|s| {
            let seq = s.next_seq();
            for msg in preset.write_messages(s.device_id, slot, seq) {
                s.send_and_confirm(&msg)?;
            }
            Ok(())
        })
    }

    pub fn erase(&mut self, slot: u16) -> Result<()> {
        self.uninterrupted(|s| {
            let seq = s.next_seq();
            let msg = p::message(s.model, s.device_id, cmd::ERASE, seq, &p::slot_bytes(slot));
            s.send_and_confirm(&msg)
        })
    }
}
