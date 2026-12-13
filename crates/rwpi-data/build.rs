//! Gives the build an identity of the code the service runs (`RWPI_BUILD`), so a
//! UI can tell a service built from other code apart even when both speak the
//! same protocol (see `service::protocol::BUILD`).

use std::path::{Path, PathBuf};

/// What the service's program is built from: this crate, the service's own
/// crate, and the dependencies' versions. The UI's own code is left out: a
/// change to it alone needs no new service.
const INPUTS: &[&str] = &[
    "build.rs",
    "Cargo.toml",
    "src",
    "../rwpi-service/Cargo.toml",
    "../rwpi-service/src",
    "../../Cargo.toml",
    "../../Cargo.lock",
];

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by Cargo"));
    let mut hash = Fnv::new();
    for input in INPUTS {
        println!("cargo:rerun-if-changed={input}");
        add(&mut hash, input, &root.join(input));
    }
    println!("cargo:rustc-env=RWPI_BUILD={:016x}", hash.0);
}

/// Adds a file, or a directory's files in name order, with their names relative
/// to this crate (the same in every checkout), so a renamed or moved file
/// changes the identity too.
fn add(hash: &mut Fnv, name: &str, path: &Path) {
    if path.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(path)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", path.display()))
            .map(|entry| {
                entry
                    .expect("a directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        entries.sort();
        for entry in entries {
            add(hash, &format!("{name}/{entry}"), &path.join(&entry));
        }
    } else if let Ok(contents) = std::fs::read(path) {
        hash.write(name.as_bytes());
        hash.write(&(contents.len() as u64).to_le_bytes());
        hash.write(&contents);
    }
}

/// FNV-1a, 64 bits: stable across Rust versions, unlike `DefaultHasher`.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}
