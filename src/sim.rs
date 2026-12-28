//! A stand-in Protein or Crema for trying the app and testing it without hardware.

use crate::protocol::{self as p, cmd, Model, Preset, SLOTS};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

pub type Memory = Arc<Mutex<BTreeMap<u16, Preset>>>;

/// Faults for tests.
#[derive(Clone, Default)]
pub struct Faults {
    /// Ignore every nth message.
    pub drop_every: Option<usize>,
    /// Refuse all writes with this code.
    pub refuse: Option<u8>,
    /// Hang up after this many messages.
    pub unplug_after: Option<usize>,
}

pub fn demo_memory(model: Model) -> Memory {
    let names = [
        ("Glass Harbour", 2), ("Low Tide", 5), ("Copper Wire", 4), ("Night Bus", 12), ("Paper Organ", 6),
        ("Rust Belt", 11), ("Slow Comet", 2), ("Tin Choir", 13), ("Rubber Stamp", 5), ("Pin Drop", 8),
        ("Static Garden", 14), ("Marble Run", 16), ("Fog Signal", 7), ("Second Hand", 17), ("Velvet Fuse", 1),
        ("Ninth Floor", 18), ("Salt Flat", 12), ("Kettle Drum", 10), ("Lamp Post", 3), ("Wide Load", 5),
    ];
    let mem = names.iter().enumerate().map(|(i, (n, c))| {
        let slot = if i < 14 { i + 1 } else { i + 5 };
        (slot as u16, p::demo_preset(model, n, *c))
    });
    Arc::new(Mutex::new(mem.collect()))
}

pub fn spawn(model: Model, memory: Memory, faults: Faults) -> OwnedFd {
    let (ours, theirs) = UnixStream::pair().expect("socket pair");
    theirs.set_nonblocking(true).expect("nonblocking socket");
    std::thread::spawn(move || run(ours, model, memory, faults));
    theirs.into()
}

fn run(mut io: UnixStream, model: Model, memory: Memory, faults: Faults) {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let mut incoming: Vec<Vec<u8>> = Vec::new();
    let mut count = 0;
    while let Ok(n) = io.read(&mut buf) {
        if n == 0 {
            return;
        }
        data.extend_from_slice(&buf[..n]);
        while let Some(end) = data.iter().position(|b| *b == 0xF7) {
            let msg: Vec<u8> = data.drain(..=end).collect();
            count += 1;
            if faults.unplug_after.is_some_and(|n| count > n) {
                return;
            }
            if faults.drop_every.is_some_and(|n| count % n == 0) || p::model_of(&msg) != Some(model) {
                continue;
            }
            let replies = answer(model, &msg, &memory, &mut incoming, &faults);
            // Active sensing in front, as real devices do.
            if io.write_all(&[0xFE]).and_then(|_| io.write_all(&replies.concat())).is_err() {
                return;
            }
        }
    }
}

fn answer(model: Model, m: &[u8], memory: &Memory, incoming: &mut Vec<Vec<u8>>, faults: &Faults) -> Vec<Vec<u8>> {
    let seq = m[5];
    let mut mem = memory.lock().unwrap();
    let ack = |code: u8| vec![p::message(model, 0, cmd::ACK, seq, &[0, code])];
    match m[4] {
        cmd::VERSION_REQUEST => vec![p::message(model, 0, cmd::VERSION, seq, b"SIM 1.0     ")],
        cmd::NAMES_REQUEST => {
            const PER: u16 = 24;
            let total = SLOTS.div_ceil(PER) as u8;
            (0..total)
                .map(|i| {
                    let first = i as u16 * PER + 1;
                    let [hi, lo] = p::slot_bytes(first);
                    let mut payload = vec![total, i + 1, hi, lo];
                    for s in first..(first + PER).min(SLOTS + 1) {
                        let mut record = [0u8; 32];
                        if let Some(preset) = mem.get(&s) {
                            let name = preset.name();
                            record[..name.len()].copy_from_slice(name.as_bytes());
                            record[24] = preset.category();
                        }
                        payload.extend(record);
                    }
                    p::message(model, 0, cmd::NAMES, seq, &payload)
                })
                .collect()
        }
        cmd::DUMP_REQUEST => mem.get(&p::slot_from_bytes(m[6], m[7])).map(|x| x.parts().to_vec()).unwrap_or_default(),
        cmd::WRITE => {
            if let Some(code) = faults.refuse {
                return ack(code);
            }
            let (total, part) = (m[8] as usize, m[9] as usize);
            if part == 1 {
                incoming.clear();
            }
            if part == incoming.len() + 1 {
                incoming.push(m.to_vec());
            }
            if incoming.len() == total && part == total {
                if let Some(preset) = Preset::from_write_messages(incoming) {
                    mem.insert(p::slot_from_bytes(m[6], m[7]), preset);
                }
            }
            ack(0)
        }
        cmd::ERASE => {
            if let Some(code) = faults.refuse {
                return ack(code);
            }
            mem.remove(&p::slot_from_bytes(m[6], m[7]));
            ack(0)
        }
        _ => vec![],
    }
}
