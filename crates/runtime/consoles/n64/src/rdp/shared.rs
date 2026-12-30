//! RDRAM as the RDP reads and draws to it: the jobs of a flush, on
//! different threads, share it.

use std::marker::PhantomData;

/// RDRAM, borrowed for drawing. Copies of it reach the same bytes, so it
/// gives out and takes values, never references: two jobs may not both
/// hold a `&mut` to RDRAM, even if they use different parts of it.
#[derive(Clone, Copy)]
pub struct Ram<'a> {
    start: *mut u8,
    len: usize,
    /// The bits only the RDP sees, a byte for each 16 bits of RDRAM.
    hidden: *mut u8,
    hidden_len: usize,
    rdram: PhantomData<&'a mut [u8]>,
}

impl<'a> Ram<'a> {
    /// RDRAM and its hidden bits: a ninth to each byte, which only the RDP
    /// reads and writes. `hidden` has the two of each 16 bits. Without them
    /// they read as ones.
    pub fn new(rdram: &'a mut [u8], hidden: &'a mut [u8]) -> Ram<'a> {
        Ram {
            start: rdram.as_mut_ptr(),
            len: rdram.len(),
            hidden: hidden.as_mut_ptr(),
            hidden_len: hidden.len(),
            rdram: PhantomData,
        }
    }

    pub fn len(self) -> usize {
        self.len
    }

    /// Where `N` bytes at `at` are, if RDRAM has them all.
    #[inline(always)]
    fn at<const N: usize>(self, at: usize) -> Option<*mut [u8; N]> {
        let fits = at <= self.len && self.len - at >= N;
        // SAFETY: the bytes are in the slice `new` was given.
        fits.then(|| unsafe { self.start.add(at) }.cast())
    }

    /// The `N` bytes at `at`, or nothing if they aren't all there.
    #[inline(always)]
    pub fn get<const N: usize>(self, at: usize) -> Option<[u8; N]> {
        // SAFETY: `at` checked the bytes are there, the slice is borrowed for
        // as long as `self` lives, and no other thread writes them: a `Ram`
        // stays on its thread, except as `Shared` allows.
        self.at(at).map(|p| unsafe { p.read() })
    }

    /// Write `bytes` at `at`, if there is room for them all. Returns whether
    /// there was.
    #[inline(always)]
    pub fn put<const N: usize>(self, at: usize, bytes: [u8; N]) -> bool {
        let Some(p) = self.at(at) else {
            return false;
        };
        // SAFETY: as in `get`; and no other thread reads them.
        unsafe { p.write(bytes) };
        true
    }

    /// Where the hidden bits of `N` 16-bit numbers are, the first at `at`.
    #[inline(always)]
    fn hidden_at<const N: usize>(self, at: usize) -> Option<*mut [u8; N]> {
        let at = at >> 1;
        let fits = at <= self.hidden_len && self.hidden_len - at >= N;
        // SAFETY: the bytes are in the slice `new` was given.
        fits.then(|| unsafe { self.hidden.add(at) }.cast())
    }

    /// The hidden bits of `N` 16-bit numbers, the first at `at`.
    #[inline(always)]
    pub fn hidden<const N: usize>(self, at: usize) -> [u8; N] {
        // SAFETY: as in `get`, their numbers being this thread's.
        self.hidden_at(at).map_or([3; N], |p| unsafe { p.read() })
    }

    /// Write the hidden bits of `N` 16-bit numbers, the first at `at`.
    #[inline(always)]
    pub fn put_hidden<const N: usize>(self, at: usize, bits: [u8; N]) {
        if let Some(p) = self.hidden_at(at) {
            // SAFETY: as in `put`, their numbers being this thread's.
            unsafe { p.write(bits) };
        }
    }

    /// Fill `len` bytes at `at` with `four`, over and over, if they are all
    /// there. Returns whether they are.
    pub fn fill(self, at: usize, len: usize, four: [u8; 4]) -> bool {
        if at > self.len || self.len - at < len {
            return false;
        }
        let sixteen: [u8; 16] = std::array::from_fn(|i| four[i & 3]);
        let mut done = 0;
        while len - done >= 16 {
            self.put(at + done, sixteen);
            done += 16;
        }
        for i in done..len {
            self.put(at + i, [four[i & 3]]);
        }
        true
    }
}

/// A [`Ram`] that jobs on several threads use at once.
pub struct Shared<'a>(Ram<'a>);

// SAFETY: whoever makes a `Shared` promises that its users keep apart.
unsafe impl Sync for Shared<'_> {}

impl<'a> Shared<'a> {
    /// # Safety
    ///
    /// No job may touch a byte that another one writes, until all are done.
    pub unsafe fn new(rdram: &'a mut [u8], hidden: &'a mut [u8]) -> Shared<'a> {
        Shared(Ram::new(rdram, hidden))
    }

    /// RDRAM, for one job.
    pub fn ram(&self) -> Ram<'a> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_only_what_is_there() {
        let mut bytes = [1, 2, 3, 4];
        let mut hidden = [0, 1];
        let ram = Ram::new(&mut bytes, &mut hidden);
        assert_eq!((ram.hidden(2), ram.hidden(0)), ([1], [0, 1]));
        assert_eq!((ram.hidden(4), ram.hidden(2)), ([3], [3, 3]));
        ram.put_hidden(2, [2, 2]);
        ram.put_hidden(2, [2]);
        assert_eq!(ram.get(2), Some([3, 4]));
        assert_eq!(ram.get::<2>(3), None);
        assert_eq!(ram.get::<1>(4), None);
        assert_eq!(ram.get::<2>(usize::MAX), None);
        assert!(ram.put(0, [9, 8]));
        assert!(!ram.put(3, [7, 7]));
        assert_eq!(ram.get(0), Some([9, 8, 3, 4]));
        assert!(!ram.fill(2, 3, [5; 4]) && !ram.fill(5, 0, [5; 4]));
        assert!(ram.fill(2, 2, [5, 6, 7, 8]));
        assert_eq!((bytes, hidden), ([9, 8, 5, 6], [0, 2]));
    }
}
