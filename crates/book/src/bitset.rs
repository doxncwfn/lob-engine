/// Two-level occupancy bitset (`l0`: 64 ticks/word, `l1`: 64 `l0`-words/word)
/// enabling O(1) nearest-occupied-tick queries via hardware bit-scan intrinsics.
pub(crate) struct TwoLevelBitset {
    capacity: usize,
    l0: Box<[u64]>,
    l1: Box<[u64]>,
}

impl TwoLevelBitset {
    pub(crate) fn new(capacity: usize) -> Self {
        assert!(
            capacity >= 4096 && capacity.is_power_of_two(),
            "bitset capacity must be a power of two >= 4096, got {capacity}"
        );
        let l0_len = capacity / 64;
        let l1_len = l0_len / 64;
        Self {
            capacity,
            l0: vec![0u64; l0_len].into_boxed_slice(),
            l1: vec![0u64; l1_len].into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn set(&mut self, idx: usize) {
        let w0 = idx >> 6;
        let b0 = idx & 63;
        self.l0[w0] |= 1u64 << b0;
        self.l1[w0 >> 6] |= 1u64 << (w0 & 63);
    }

    #[inline]
    pub(crate) fn clear(&mut self, idx: usize) {
        let w0 = idx >> 6;
        let b0 = idx & 63;
        let word = &mut self.l0[w0];
        *word &= !(1u64 << b0);
        if *word == 0 {
            self.l1[w0 >> 6] &= !(1u64 << (w0 & 63));
        }
    }

    pub(crate) fn clear_all(&mut self) {
        self.l0.fill(0);
        self.l1.fill(0);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_set(&self, idx: usize) -> bool {
        (self.l0[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Returns the highest set index strictly less than `before_idx`.
    #[inline]
    pub(crate) fn prev_set(&self, before_idx: usize) -> Option<usize> {
        if before_idx == 0 {
            return None;
        }
        let idx = (before_idx - 1).min(self.capacity - 1);
        let w0 = idx >> 6;
        let b0 = idx & 63;
        let mask0 = u64::MAX >> (63 - b0);
        let m0 = self.l0[w0] & mask0;
        if m0 != 0 {
            return Some((w0 << 6) + (63 - m0.leading_zeros() as usize));
        }
        if w0 == 0 {
            return None;
        }
        let prev_w0 = w0 - 1;
        let w1 = prev_w0 >> 6;
        let b1 = prev_w0 & 63;
        let mask1 = u64::MAX >> (63 - b1);
        let m1 = self.l1[w1] & mask1;
        if m1 != 0 {
            let target_w0 = (w1 << 6) + (63 - m1.leading_zeros() as usize);
            return Some((target_w0 << 6) + (63 - self.l0[target_w0].leading_zeros() as usize));
        }
        for cur_w1 in (0..w1).rev() {
            let word = self.l1[cur_w1];
            if word != 0 {
                let target_w0 = (cur_w1 << 6) + (63 - word.leading_zeros() as usize);
                return Some((target_w0 << 6) + (63 - self.l0[target_w0].leading_zeros() as usize));
            }
        }
        None
    }

    /// Returns the lowest set index strictly greater than `after_idx`.
    #[inline]
    pub(crate) fn next_set(&self, after_idx: usize) -> Option<usize> {
        let idx = after_idx.checked_add(1)?;
        if idx >= self.capacity {
            return None;
        }
        let w0 = idx >> 6;
        let b0 = idx & 63;
        let mask0 = u64::MAX << b0;
        let m0 = self.l0[w0] & mask0;
        if m0 != 0 {
            return Some((w0 << 6) + m0.trailing_zeros() as usize);
        }
        let next_w0 = w0 + 1;
        if next_w0 >= self.l0.len() {
            return None;
        }
        let w1 = next_w0 >> 6;
        let b1 = next_w0 & 63;
        let mask1 = u64::MAX << b1;
        let m1 = self.l1[w1] & mask1;
        if m1 != 0 {
            let target_w0 = (w1 << 6) + m1.trailing_zeros() as usize;
            return Some((target_w0 << 6) + self.l0[target_w0].trailing_zeros() as usize);
        }
        for cur_w1 in (w1 + 1)..self.l1.len() {
            let word = self.l1[cur_w1];
            if word != 0 {
                let target_w0 = (cur_w1 << 6) + word.trailing_zeros() as usize;
                return Some((target_w0 << 6) + self.l0[target_w0].trailing_zeros() as usize);
            }
        }
        None
    }

    /// Iterates all set bit indices in ascending order.
    pub(crate) fn iter_set(&self) -> impl Iterator<Item = usize> + '_ {
        self.l1.iter().enumerate().flat_map(move |(w1, &l1_word)| {
            BitIter(l1_word).flat_map(move |b1| {
                let w0 = (w1 << 6) + b1;
                BitIter(self.l0[w0]).map(move |b0| (w0 << 6) + b0)
            })
        })
    }
}

struct BitIter(u64);

impl Iterator for BitIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitset_boundary_queries() {
        let cap = 8192;
        let mut bs = TwoLevelBitset::new(cap);
        let points = [0, 63, 64, 65, 4095, 4096, 4097, cap - 1];
        for &p in &points {
            bs.set(p);
            assert!(bs.is_set(p));
        }

        assert_eq!(bs.prev_set(0), None);
        assert_eq!(bs.prev_set(63), Some(0));
        assert_eq!(bs.prev_set(64), Some(63));
        assert_eq!(bs.prev_set(65), Some(64));
        assert_eq!(bs.prev_set(4095), Some(65));
        assert_eq!(bs.prev_set(4096), Some(4095));
        assert_eq!(bs.prev_set(4097), Some(4096));
        assert_eq!(bs.prev_set(cap), Some(cap - 1));

        assert_eq!(bs.next_set(0), Some(63));
        assert_eq!(bs.next_set(63), Some(64));
        assert_eq!(bs.next_set(64), Some(65));
        assert_eq!(bs.next_set(65), Some(4095));
        assert_eq!(bs.next_set(4095), Some(4096));
        assert_eq!(bs.next_set(4096), Some(4097));
        assert_eq!(bs.next_set(4097), Some(cap - 1));
        assert_eq!(bs.next_set(cap - 1), None);

        let collected: Vec<usize> = bs.iter_set().collect();
        assert_eq!(collected, points);

        bs.clear(4096);
        assert!(!bs.is_set(4096));
        assert_eq!(bs.prev_set(4097), Some(4095));
        assert_eq!(bs.next_set(4095), Some(4097));

        bs.clear_all();
        assert_eq!(bs.next_set(0), None);
        assert_eq!(bs.prev_set(cap), None);
    }
}
