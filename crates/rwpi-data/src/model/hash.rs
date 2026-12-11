//! A fast hasher for the page maps of [`crate::model::attribution`].
//!
//! A scan puts millions of small keys (a file index and a page number) into hash
//! maps. The standard library's SipHash resists hash flooding, which page numbers
//! read from the kernel cannot cause, and costs several times more per key. This
//! is the multiply-rotate hash rustc uses for its own maps (FxHash).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A `HashMap` using [`FastHasher`].
pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

#[derive(Debug, Clone, Copy, Default)]
pub struct FastHasher(u64);

/// An odd constant with well-mixed bits (from FxHash).
const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FastHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
        }
        if !rest.is_empty() {
            let mut last = [0u8; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last));
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::hash::{BuildHasher, Hash};

    fn hash_of(value: impl Hash) -> u64 {
        BuildHasherDefault::<FastHasher>::default().hash_one(value)
    }

    #[test]
    fn neighbouring_page_keys_hash_apart() {
        // The map's buckets come from the high bits (hashbrown's control bytes from
        // the top 7), so neighbouring keys must differ there too.
        let top: HashSet<u64> = (0..1024u32)
            .map(|page| hash_of((7u32, page)) >> 57)
            .collect();
        assert!(top.len() > 100, "only {} distinct top bits", top.len());
        let all: HashSet<u64> = (0..100_000u32).map(|page| hash_of((7u32, page))).collect();
        assert_eq!(all.len(), 100_000);
    }

    #[test]
    fn byte_writes_depend_on_every_byte() {
        let mut a = FastHasher::default();
        a.write(b"0123456789");
        let mut b = FastHasher::default();
        b.write(b"0123456788");
        assert_ne!(a.finish(), b.finish());
    }

    #[test]
    fn works_as_map_hasher() {
        let mut map: FastMap<(u32, u32), u32> = FastMap::default();
        for i in 0..10_000 {
            map.insert((i % 7, i), i);
        }
        assert_eq!(map.len(), 10_000);
        assert_eq!(map[&(9_998 % 7, 9_998)], 9_998);
    }
}
