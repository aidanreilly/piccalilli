//! The preset library: a plain folder of .syx files.

use crate::protocol::{self as p, Preset};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub preset: Preset,
    pub name: String,
    pub category: u8,
    pub slot: Option<u16>,
    /// Set when the file holds several presets. Such entries can be uploaded but not edited.
    pub bank: Option<String>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into())
}

pub fn default_folder() -> PathBuf {
    home().join("Music/Piccalilli")
}

fn config_file() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|d| d.is_absolute());
    base.unwrap_or_else(|| home().join(".config")).join("piccalilli/library")
}

pub fn load_folder() -> PathBuf {
    let saved = fs::read_to_string(config_file()).unwrap_or_default();
    if saved.trim().is_empty() { default_folder() } else { saved.trim_end_matches('\n').into() }
}

pub fn save_folder(folder: &Path) -> io::Result<()> {
    let file = config_file();
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(file, folder.to_string_lossy().as_bytes())
}

pub fn backup_folder(library: &Path) -> PathBuf {
    library.join("Backups")
}

pub fn is_syx(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("syx"))
}

pub fn scan(folder: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = file.path();
        if !is_syx(&path) || !path.is_file() {
            continue;
        }
        let Ok(data) = fs::read(&path) else { continue };
        let presets = p::parse_bank(&data).presets;
        let bank = (presets.len() > 1).then(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
        out.extend(presets.into_iter().map(|(slot, preset)| Entry {
            path: path.clone(),
            name: preset.name(),
            category: preset.category(),
            slot,
            bank: bank.clone(),
            preset,
        }));
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.path.cmp(&b.path)));
    out
}

pub fn file_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() { "Untitled".into() } else { clean }
}

/// Write a new file without ever replacing an existing one.
pub fn save_new(folder: &Path, stem: &str, data: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let stem = file_name(stem);
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.syx") } else { format!("{stem} {n}.syx") };
        let path = folder.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
                    let _ = fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Replace a file through a temporary neighbour, so a crash cannot leave half a preset.
fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("syx.tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

pub fn rename(entry: &Entry, name: &str) -> io::Result<()> {
    let mut preset = entry.preset.clone();
    preset.set_name(name);
    let folder = entry.path.parent().unwrap();
    save_new(folder, name, &file_bytes(entry.slot, &preset))?;
    fs::remove_file(&entry.path)
}

pub fn set_category(entry: &Entry, category: u8) -> io::Result<()> {
    let mut preset = entry.preset.clone();
    preset.set_category(category);
    replace(&entry.path, &file_bytes(entry.slot, &preset))
}

fn file_bytes(slot: Option<u16>, preset: &Preset) -> Vec<u8> {
    p::build_bank(&[(slot, preset.clone())])
}

/// Move a file into the library's Deleted folder.
pub fn delete(entry: &Entry) -> io::Result<()> {
    let folder = entry.path.parent().unwrap().join("Deleted");
    save_new(&folder, &entry.name, &fs::read(&entry.path)?)?;
    fs::remove_file(&entry.path)
}

#[derive(Default, Debug, PartialEq)]
pub struct Imported {
    pub added: usize,
    pub duplicates: usize,
    pub unreadable: usize,
}

/// Split files into single presets and add them, leaving out sounds already present.
pub fn import(folder: &Path, files: &[PathBuf]) -> io::Result<Imported> {
    let mut known: Vec<Preset> = scan(folder).into_iter().map(|e| e.preset).collect();
    let mut result = Imported::default();
    for file in files {
        let bank = p::parse_bank(&fs::read(file)?);
        if bank.presets.is_empty() || bank.skipped > 0 {
            result.unreadable += 1;
        }
        for (slot, preset) in bank.presets {
            if known.iter().any(|k| k.same_sound(&preset)) {
                result.duplicates += 1;
                continue;
            }
            save_new(folder, &preset.name(), &file_bytes(slot, &preset))?;
            known.push(preset);
            result.added += 1;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("piccalilli-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn library_life_cycle() {
        let dir = temp("library");
        let bank = dir.join("bank.bin");
        let (a, b) = (p::sample("Same/Name", 1), p::sample("Same/Name", 2));
        fs::write(&bank, p::build_bank(&[(Some(7), a.clone()), (None, b), (None, a)])).unwrap();
        assert_eq!(import(&dir, &[bank.clone()]).unwrap(), Imported { added: 2, duplicates: 1, unreadable: 0 });
        assert!(dir.join("Same_Name.syx").exists() && dir.join("Same_Name 2.syx").exists());

        let e = scan(&dir).into_iter().find(|e| e.slot == Some(7)).unwrap();
        set_category(&e, 9).unwrap();
        let e = scan(&dir).into_iter().find(|e| e.slot == Some(7)).unwrap();
        assert_eq!(e.category, 9);
        rename(&e, "Fresh").unwrap();
        let e = scan(&dir).into_iter().find(|e| e.name == "Fresh").unwrap();
        assert_eq!(e.slot, Some(7));
        delete(&e).unwrap();
        assert_eq!(scan(&dir).len(), 1);
        assert!(dir.join("Deleted/Fresh.syx").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
