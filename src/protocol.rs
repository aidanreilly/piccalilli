//! Waldorf Protein and Crema SysEx messages. See PROTOCOL.md for the full description.

pub const SLOTS: u16 = 360;
pub const NAME_LEN: usize = 24;

const SYSEX: u8 = 0xF0;
const END: u8 = 0xF7;
const WALDORF: u8 = 0x3E;
const FILE_MARKER: u8 = 0x7D;
pub const BROADCAST: u8 = 0x7F;

/// The synths share one protocol and differ in their model byte and USB ID. Their sounds
/// are not interchangeable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Protein,
    Crema,
}

impl Model {
    pub const ALL: [Model; 2] = [Model::Protein, Model::Crema];

    pub fn name(self) -> &'static str {
        match self {
            Model::Protein => "Protein",
            Model::Crema => "Crema",
        }
    }

    pub fn usb_id(self) -> &'static str {
        match self {
            Model::Protein => "12e6:002f",
            Model::Crema => "12e6:0030",
        }
    }

    fn byte(self) -> u8 {
        match self {
            Model::Protein => 0x2F,
            Model::Crema => 0x30,
        }
    }
}

pub mod cmd {
    pub const ACK: u8 = 0x0F;
    pub const DUMP: u8 = 0x10;
    pub const DUMP_REQUEST: u8 = 0x12;
    pub const WRITE: u8 = 0x13;
    pub const ERASE: u8 = 0x14;
    pub const NAMES_REQUEST: u8 = 0x20;
    pub const NAMES: u8 = 0x21;
    pub const VERSION_REQUEST: u8 = 0x40;
    pub const VERSION: u8 = 0x41;
}

// Byte offsets inside a dump message.
const SEQ: usize = 5;
const TOTAL: usize = 6;
const PART: usize = 7;
const CATEGORY: usize = 9;
const NAME: usize = 10;

pub const CATEGORIES: [&str; 19] = [
    "Uncategorized", "Synth", "Pad", "Keys", "Lead", "Bass", "Organ", "Brass", "Mallets",
    "Percussive", "Drum", "Gated", "Atmo", "Vocal", "Noise", "FX", "Arp", "Sequence", "Chord",
];

pub fn category_name(c: u8) -> &'static str {
    CATEGORIES.get(c as usize).copied().unwrap_or("Unknown")
}

/// Slots are numbered from 1 on the synth and from 0 on the wire.
pub fn slot_bytes(slot: u16) -> [u8; 2] {
    let n = slot - 1;
    [(n >> 7) as u8 & 0x07, n as u8 & 0x7F]
}

pub fn slot_from_bytes(hi: u8, lo: u8) -> u16 {
    ((hi as u16) << 7 | lo as u16) + 1
}

fn checksum(msg: &[u8]) -> u8 {
    msg[1..msg.len() - 2].iter().fold(0u8, |a, b| a.wrapping_add(*b)) & 0x7F
}

fn seal(msg: &mut [u8]) {
    let n = msg.len();
    msg[n - 2] = checksum(msg);
}

pub fn is_valid(msg: &[u8]) -> bool {
    let n = msg.len();
    n >= 8
        && msg[0] == SYSEX
        && msg[n - 1] == END
        && msg[1..n - 1].iter().all(|b| *b < 0x80)
        && msg[n - 2] == checksum(msg)
}

/// The synth a message belongs to. None if it is damaged or from something else.
pub fn model_of(msg: &[u8]) -> Option<Model> {
    if !is_valid(msg) || msg[1] != WALDORF {
        return None;
    }
    Model::ALL.into_iter().find(|m| m.byte() == msg[2])
}

pub fn message(model: Model, device: u8, command: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut m = vec![SYSEX, WALDORF, model.byte(), device, command, seq];
    m.extend_from_slice(payload);
    m.extend_from_slice(&[0, END]);
    seal(&mut m);
    m
}

/// One complete preset: every message of its dump, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    model: Model,
    parts: Vec<Vec<u8>>,
}

impl Preset {
    pub fn from_parts(parts: Vec<Vec<u8>>) -> Option<Self> {
        let total = parts.len();
        if total == 0 || total > 127 || parts[0].len() < NAME + NAME_LEN + 2 {
            return None;
        }
        let model = model_of(&parts[0])?;
        let ok = parts.iter().enumerate().all(|(i, m)| {
            model_of(m) == Some(model)
                && m.len() >= 10
                && m[4] == cmd::DUMP
                && m[TOTAL] as usize == total
                && m[PART] as usize == i + 1
                && m[SEQ] == parts[0][SEQ]
        });
        ok.then_some(Self { model, parts })
    }

    pub fn model(&self) -> Model {
        self.model
    }

    pub fn name(&self) -> String {
        read_name(&self.parts[0][NAME..NAME + NAME_LEN])
    }

    pub fn category(&self) -> u8 {
        self.parts[0][CATEGORY]
    }

    pub fn set_name(&mut self, name: &str) {
        let mut field = [0u8; NAME_LEN];
        let printable = name.bytes().filter(|b| (0x20..=0x7E).contains(b));
        field.iter_mut().zip(printable).for_each(|(f, b)| *f = b);
        self.parts[0][NAME..NAME + NAME_LEN].copy_from_slice(&field);
        seal(&mut self.parts[0]);
    }

    pub fn set_category(&mut self, category: u8) {
        if (category as usize) < CATEGORIES.len() {
            self.parts[0][CATEGORY] = category;
            seal(&mut self.parts[0]);
        }
    }

    /// The messages that store this preset in `slot`.
    pub fn write_messages(&self, device: u8, slot: u16, seq: u8) -> Vec<Vec<u8>> {
        let [hi, lo] = slot_bytes(slot);
        self.parts
            .iter()
            .map(|m| {
                let mut payload = vec![hi, lo];
                payload.extend_from_slice(&m[TOTAL..m.len() - 2]);
                message(self.model, device, cmd::WRITE, seq, &payload)
            })
            .collect()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.parts.concat()
    }

    /// Compare the sound data, ignoring the device ID and message counter.
    pub fn same_sound(&self, other: &Self) -> bool {
        self.model == other.model
            && self.parts.len() == other.parts.len()
            && self.parts.iter().zip(&other.parts).all(|(a, b)| a[TOTAL..a.len() - 2] == b[TOTAL..b.len() - 2])
    }

    /// Rebuild a dump from write messages. Used by the simulator.
    pub fn from_write_messages(msgs: &[Vec<u8>]) -> Option<Self> {
        let model = model_of(msgs.first()?)?;
        Self::from_parts(msgs.iter().map(|m| message(model, m[3], cmd::DUMP, 1, &m[8..m.len() - 2])).collect())
    }

    pub fn parts(&self) -> &[Vec<u8>] {
        &self.parts
    }
}

pub fn read_name(field: &[u8]) -> String {
    let text: String = field
        .iter()
        .skip_while(|b| !(0x20..=0x7E).contains(*b))
        .take_while(|b| (0x20..=0x7E).contains(*b))
        .map(|b| *b as char)
        .collect();
    text.trim().to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub number: u16,
    /// None when the slot is empty.
    pub preset: Option<(String, u8)>,
}

/// One message of a name listing.
pub struct NamesPart {
    pub total: u8,
    pub part: u8,
    pub slots: Vec<Slot>,
}

const RECORD: usize = 32;

pub fn parse_names(m: &[u8]) -> Option<NamesPart> {
    if model_of(m).is_none() || m[4] != cmd::NAMES || m.len() < 12 + RECORD || (m.len() - 12) % RECORD != 0 {
        return None;
    }
    let first = slot_from_bytes(m[8], m[9]);
    let slots = m[10..m.len() - 2]
        .chunks(RECORD)
        .enumerate()
        .map(|(i, r)| {
            let name = read_name(&r[..NAME_LEN]);
            Slot { number: first + i as u16, preset: (!name.is_empty()).then_some((name, r[NAME_LEN])) }
        })
        .collect();
    Some(NamesPart { total: m[TOTAL], part: m[PART], slots })
}

/// A note stored in bank files that gives the slot of the preset that follows.
pub fn slot_marker(slot: u16) -> Vec<u8> {
    let [hi, lo] = slot_bytes(slot);
    let mut m = vec![SYSEX, WALDORF, FILE_MARKER, 0, 1, 0, hi, lo, 0, END];
    seal(&mut m);
    m
}

pub fn split_messages(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, b) in data.iter().enumerate() {
        match *b {
            SYSEX => start = Some(i),
            END => {
                if let Some(s) = start.take() {
                    out.push(&data[s..=i]);
                }
            }
            _ => {}
        }
    }
    out
}

#[derive(Default)]
pub struct Bank {
    pub presets: Vec<(Option<u16>, Preset)>,
    /// Messages that did not belong to a complete preset.
    pub skipped: usize,
}

pub fn parse_bank(data: &[u8]) -> Bank {
    let mut bank = Bank::default();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut slot = None;
    for m in split_messages(data) {
        if is_valid(m) && m.len() == 10 && m[1] == WALDORF && m[2] == FILE_MARKER && m[4] == 1 {
            bank.skipped += parts.len();
            parts.clear();
            slot = Some(slot_from_bytes(m[6] & 7, m[7])).filter(|s| *s <= SLOTS);
            continue;
        }
        if model_of(m).is_none() || m[4] != cmd::DUMP || m.len() < 10 {
            bank.skipped += 1 + parts.len();
            parts.clear();
            slot = None;
            continue;
        }
        if m[PART] as usize != parts.len() + 1 {
            bank.skipped += parts.len();
            parts.clear();
            if m[PART] != 1 {
                bank.skipped += 1;
                slot = None;
                continue;
            }
        }
        parts.push(m.to_vec());
        if m[PART] == m[TOTAL] {
            let n = parts.len();
            match Preset::from_parts(std::mem::take(&mut parts)) {
                Some(p) => bank.presets.push((slot, p)),
                None => bank.skipped += n,
            }
            slot = None;
        }
    }
    bank.skipped += parts.len();
    bank
}

pub fn build_bank(presets: &[(Option<u16>, Preset)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (slot, p) in presets {
        if let Some(s) = slot {
            out.extend(slot_marker(*s));
        }
        out.extend(p.to_bytes());
    }
    out
}

#[cfg(test)]
pub fn sample(name: &str, category: u8) -> Preset {
    demo_preset(Model::Protein, name, category)
}

/// A made-up preset with the real message layout and no usable sound.
pub fn demo_preset(model: Model, name: &str, category: u8) -> Preset {
    let sizes = [1016usize, 990, 990, 990, 990, 720];
    let parts = sizes
        .iter()
        .enumerate()
        .map(|(i, len)| {
            let mut payload = vec![sizes.len() as u8, i as u8 + 1];
            payload.extend((0..len - 10).map(|k| ((k * 7 + i) & 0x7F) as u8));
            message(model, 0, cmd::DUMP, 1, &payload)
        })
        .collect();
    let mut p = Preset::from_parts(parts).expect("demo preset is well formed");
    p.set_name(name);
    p.set_category(category);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_match_the_documented_bytes() {
        // Sum of 3E 2F 7F 40 05 is 0x131, which leaves 0x31 in seven bits.
        assert_eq!(message(Model::Protein, BROADCAST, cmd::VERSION_REQUEST, 5, &[]), [0xF0, 0x3E, 0x2F, 0x7F, 0x40, 5, 0x31, 0xF7]);
        assert_eq!(message(Model::Crema, BROADCAST, cmd::VERSION_REQUEST, 5, &[]), [0xF0, 0x3E, 0x30, 0x7F, 0x40, 5, 0x32, 0xF7]);
        assert_eq!(slot_bytes(1), [0, 0]);
        assert_eq!(slot_bytes(129), [1, 0]);
        assert_eq!(slot_bytes(360), [2, 103]);
        for s in 1..=SLOTS {
            let [h, l] = slot_bytes(s);
            assert_eq!(slot_from_bytes(h, l), s);
        }
    }

    #[test]
    fn rename_and_recategorize_change_only_their_fields() {
        let a = sample("before", 2);
        let mut b = a.clone();
        b.set_name("After é name that is far too long");
        assert_eq!(b.name(), "After  name that is far");
        b.set_category(12);
        assert_eq!(b.category(), 12);
        assert!(Preset::from_parts(b.parts().to_vec()).is_some());
        b.set_name("before");
        b.set_category(2);
        assert_eq!(a, b);
    }

    #[test]
    fn banks_round_trip_with_slots() {
        let presets = vec![(Some(5), sample("one", 1)), (Some(360), sample("two", 2)), (None, sample("three", 3))];
        let bank = parse_bank(&build_bank(&presets));
        assert_eq!(bank.presets, presets);
        assert_eq!(bank.skipped, 0);
    }

    #[test]
    fn damaged_messages_are_skipped() {
        let mut data = build_bank(&[(None, sample("bad", 1)), (None, sample("good", 1))]);
        data[500] ^= 1;
        let bank = parse_bank(&data);
        assert_eq!(bank.presets.len(), 1);
        assert_eq!(bank.presets[0].1.name(), "good");
        assert!(bank.skipped > 0);
    }

    #[test]
    fn write_messages_carry_the_sound_unchanged() {
        let p = sample("write", 4);
        let msgs = p.write_messages(3, 200, 9);
        assert!(msgs.iter().all(|m| model_of(m) == Some(Model::Protein) && m[3] == 3 && m[4] == cmd::WRITE && m[5] == 9));
        assert_eq!(&msgs[0][6..8], &slot_bytes(200));
        assert!(Preset::from_write_messages(&msgs).unwrap().same_sound(&p));
    }

    #[test]
    fn banks_keep_the_two_synths_apart() {
        let protein = demo_preset(Model::Protein, "same", 1);
        let crema = demo_preset(Model::Crema, "same", 1);
        assert!(!protein.same_sound(&crema));
        let presets = vec![(Some(1), protein.clone()), (Some(1), crema.clone())];
        let bank = parse_bank(&build_bank(&presets));
        assert_eq!((bank.presets, bank.skipped), (presets, 0));
        // A dump that mixes messages from both is damaged.
        let mut parts = protein.parts().to_vec();
        parts[3] = crema.parts()[3].clone();
        assert!(Preset::from_parts(parts).is_none());
    }

    /// Set PICCALILLI_TEST_BANK to a real .syx bank to check it survives a round trip.
    #[test]
    fn real_bank() {
        let Ok(path) = std::env::var("PICCALILLI_TEST_BANK") else { return };
        let data = std::fs::read(path).unwrap();
        let bank = parse_bank(&data);
        assert!(!bank.presets.is_empty());
        assert_eq!(bank.skipped, 0);
        assert_eq!(build_bank(&bank.presets), data);
    }
}
