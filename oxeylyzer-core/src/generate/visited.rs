//! Remembers where a search has been.

/// A set of byte strings that all have the same length.
#[derive(Default)]
pub(crate) struct Visited {
    entries: Vec<u8>,
    amount: usize,
    /// One more than the index of an entry, or 0 if it's empty. The length is a power of 2.
    slots: Vec<u32>,
}

impl Visited {
    /// Returns whether it wasn't in there yet.
    pub fn insert(&mut self, entry: &[u8]) -> bool {
        if self.amount * 2 >= self.slots.len() {
            self.grow(entry.len());
        }

        let mask = self.slots.len() - 1;
        let mut slot = hash(entry) & mask;
        while self.slots[slot] != 0 {
            let start = (self.slots[slot] as usize - 1) * entry.len();
            if self.entries[start..start + entry.len()] == *entry {
                return false;
            }
            slot = (slot + 1) & mask;
        }

        self.entries.extend(entry);
        self.amount += 1;
        self.slots[slot] = self.amount as u32;
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.amount = 0;
        self.slots.fill(0);
    }

    fn grow(&mut self, entry_len: usize) {
        let new_len = (self.slots.len() * 2).max(1024);
        let mask = new_len - 1;
        self.slots.clear();
        self.slots.resize(new_len, 0);

        for (i, entry) in (1..).zip(self.entries.chunks_exact(entry_len.max(1))) {
            let mut slot = hash(entry) & mask;
            while self.slots[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.slots[slot] = i;
        }
    }
}

fn hash(entry: &[u8]) -> usize {
    let (words, rest) = entry.as_chunks::<8>();
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);

    let hash = words.iter().chain([&last]).fold(0u64, |hash, word| {
        (hash.rotate_left(5) ^ u64::from_le_bytes(*word)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    });
    (hash >> 32) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_everything() {
        let mut visited = Visited::default();
        let entries = (0..5000u32).map(|i| {
            let [a, b, c, d] = i.to_le_bytes();
            [a, 1, 2, 3, 4, 5, 6, b, c, d]
        });

        assert!(entries.clone().all(|entry| visited.insert(&entry)));
        assert!(!entries.clone().any(|entry| visited.insert(&entry)));

        visited.clear();
        assert!(entries.clone().all(|entry| visited.insert(&entry)));
    }
}
