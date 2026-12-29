//! A bounded clock cache. Reads give active files a second chance without
//! allocating or moving their paths on the event thread.
use std::collections::HashMap;

struct Entry {
    slot: usize,
    used: bool,
    path: String,
}

#[derive(Default)]
pub(super) struct Cache<const LIMIT: usize> {
    entries: HashMap<u64, Entry>,
    slots: Vec<u64>,
    hand: usize,
    pub(super) evictions: u64,
}

impl<const LIMIT: usize> Cache<LIMIT> {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn contains(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }

    pub(super) fn get(&mut self, key: u64) -> Option<&str> {
        let entry = self.entries.get_mut(&key)?;
        entry.used = true;
        Some(&entry.path)
    }

    pub(super) fn remove(&mut self, key: u64) {
        if let Some(entry) = self.entries.remove(&key) {
            self.slots.swap_remove(entry.slot);
            if let Some(moved) = self.slots.get(entry.slot) {
                self.entries
                    .get_mut(moved)
                    .expect("every slot has an entry")
                    .slot = entry.slot;
            }
        }
    }

    pub(super) fn insert(&mut self, key: u64, path: String, active: bool) {
        if key == 0 {
            return;
        }
        if path.is_empty() {
            self.remove(key);
            return;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.path = path;
            entry.used = active;
            return;
        }
        let slot = if self.slots.len() < LIMIT {
            self.slots.push(key);
            self.slots.len() - 1
        } else {
            loop {
                let slot = self.hand;
                self.hand = (slot + 1) % LIMIT;
                let victim = self.slots[slot];
                let entry = self
                    .entries
                    .get_mut(&victim)
                    .expect("every slot has an entry");
                if std::mem::take(&mut entry.used) {
                    continue;
                }
                self.entries.remove(&victim);
                self.evictions += 1;
                self.slots[slot] = key;
                break slot;
            }
        };
        self.entries.insert(
            key,
            Entry {
                slot,
                used: active,
                path,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_spares_recent_hits_and_reuses_removed_slots() {
        let mut cache = Cache::<3>::default();
        for key in 1..=3 {
            cache.insert(key, key.to_string(), false);
        }
        assert_eq!(cache.get(1), Some("1"));
        cache.insert(4, "4".into(), true);
        assert!(cache.contains(1) && !cache.contains(2) && cache.contains(3));
        cache.remove(1);
        cache.remove(3);
        cache.insert(5, "5".into(), false);
        cache.insert(4, "updated".into(), true);
        assert_eq!(cache.get(4), Some("updated"));
        assert_eq!(cache.evictions, 1);
        assert_eq!(cache.len(), 2);
        for key in 6..100 {
            cache.insert(key, key.to_string(), true);
            assert_eq!(cache.len(), 3);
        }
    }
}
