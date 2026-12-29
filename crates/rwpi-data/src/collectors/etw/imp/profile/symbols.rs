//! Resolve kernel frames locally. An export identifies only its own x64 unwind
//! range, never the potentially large gap before the next exported function.

use crate::collectors::drivers;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Symbols {
    images: BTreeMap<u64, (u64, String)>,
    functions: BTreeMap<u64, (u64, String)>,
}

impl Symbols {
    pub fn load() -> anyhow::Result<Self> {
        let mut symbols = Self::default();
        for image in drivers::modules()?.into_iter().filter(|m| m.base != 0) {
            if image.name.eq_ignore_ascii_case("ntoskrnl.exe") {
                if let Ok(dir) = drivers::windows_dir() {
                    if let Ok(bytes) = std::fs::read(format!(r"{dir}\System32\ntoskrnl.exe")) {
                        symbols.functions = exports(&bytes, image.size).unwrap_or_default();
                    }
                }
            }
            symbols.images.insert(image.base, (image.size, image.name));
        }
        anyhow::ensure!(
            !symbols.images.is_empty(),
            "Windows hid the kernel module addresses"
        );
        Ok(symbols)
    }

    pub fn lookup(&self, pc: u64) -> &str {
        let Some((&base, (size, name))) = self.images.range(..=pc).next_back() else {
            return "?";
        };
        let rva = pc - base;
        if rva >= *size {
            return "?";
        }
        if name.eq_ignore_ascii_case("ntoskrnl.exe") {
            if let Some((_, (end, symbol))) = self.functions.range(..=rva).next_back() {
                if rva < *end {
                    return symbol;
                }
            }
        }
        name
    }
}

fn word(b: &[u8], offset: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(offset..offset + 2)?.try_into().ok()?) as usize)
}

fn dword(b: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

fn exports(bytes: &[u8], size: u64) -> Option<BTreeMap<u64, (u64, String)>> {
    // PE32+ optional header, then section table. All arithmetic is on x64
    // usize with offsets/lengths from at most 32-bit fields.
    let pe = bytes.get(dword(bytes, 60)?..)?;
    let header = pe.get(24..)?;
    if pe.get(..4)? != b"PE\0\0" || word(header, 0)? != 0x20b || dword(header, 56)? as u64 != size {
        return None;
    }
    let start = word(pe, 20)?;
    let sections = header.get(start..start + 40 * word(pe, 6)?)?;
    let at = |rva: usize| {
        sections.as_chunks::<40>().0.iter().find_map(|s| {
            let offset = rva.checked_sub(dword(s, 12)?)?;
            let raw = dword(s, 20)?;
            let size = dword(s, 16)?;
            (offset < size).then_some(())?;
            bytes.get(raw + offset..raw + size)
        })
    };
    let directory = at(dword(header, 112)?)?;
    let functions = at(dword(directory, 28)?)?;
    let names = at(dword(directory, 32)?)?;
    let ordinals = at(dword(directory, 36)?)?;
    // IMAGE_DIRECTORY_ENTRY_EXCEPTION contains RUNTIME_FUNCTION triples.
    let unwind = at(dword(header, 136)?)?.get(..dword(header, 140)?)?;
    let mut ranges = BTreeMap::new();
    for entry in unwind.as_chunks::<12>().0 {
        ranges.insert(dword(entry, 0)?, dword(entry, 4)?);
    }
    let mut map = BTreeMap::new();
    for i in 0..dword(directory, 24)? {
        let begin = dword(functions, 4 * word(ordinals, i * 2)?)?;
        let Some(&end) = ranges.get(&begin) else {
            continue;
        };
        let raw = at(dword(names, 4 * i)?)?;
        let len = raw.iter().take(256).position(|&b| b == 0)?;
        let name = std::str::from_utf8(&raw[..len]).ok()?;
        map.insert(begin as u64, (end as u64, name.to_owned()));
    }
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_real_kernel_exports_without_guessing_in_gaps() {
        let bytes = std::fs::read(format!(
            r"{}\System32\ntoskrnl.exe",
            drivers::windows_dir().unwrap()
        ))
        .unwrap();
        let size = dword(&bytes, dword(&bytes, 60).unwrap() + 24 + 56).unwrap() as u64;
        let functions = exports(&bytes, size).unwrap();
        assert!(functions.values().any(|(_, name)| name == "NtWriteFile"));
        let symbols = Symbols {
            images: BTreeMap::from([(100, (size, "ntoskrnl.exe".into()))]),
            functions,
        };
        assert_eq!(symbols.lookup(100), "ntoskrnl.exe");
        assert_eq!(symbols.lookup(100 + size), "?");
        assert!(exports(&bytes[..64], size).is_none());
    }
}
