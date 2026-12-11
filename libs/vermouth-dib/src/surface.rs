//! Bounds-checked access to DIB memory.
//!
//! A DIB is `height` rows of `|stride|` bytes. `bits.ptr` points at the top
//! row and the stride is negative for bottom-up DIBs, so the memory spans
//! rows 0 to `height - 1` on whichever side of `bits.ptr` the stride points.
//! Every access is checked against that span: a bad coordinate panics
//! (caught at the FFI edge) instead of touching memory outside the bitmap,
//! which is what the C primitives would do.
//!
//! Reads and writes copy bytes through raw pointers rather than handing out
//! slices of DIB memory. That keeps unaligned bits safe, and lets a source
//! and a destination be the same bitmap (BitBlt to itself) without creating
//! aliasing references.

use std::ptr;

/// One DIB's memory, as a span of bytes around `base`.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    base: *mut u8,
    lo: isize,
    hi: isize,
    stride: isize,
}

impl Surface {
    /// A surface of `height` rows of `stride` bytes whose top row is at
    /// `base`.
    ///
    /// # Safety
    ///
    /// Unless the span is empty, `base` must point to memory that is valid
    /// for reads and writes over the whole span described above, for as
    /// long as the surface is used.
    pub unsafe fn new(base: *mut u8, stride: i32, height: i32) -> Surface {
        let stride = stride as isize;
        let height = height.max(0) as isize;
        let (lo, hi) = if base.is_null() || height == 0 || stride == 0 {
            (0, 0)
        } else {
            let last = (height - 1) * stride;
            (last.min(0), last.max(0) + stride.abs())
        };
        Surface {
            base,
            lo,
            hi,
            stride,
        }
    }

    /// Byte offset of row `row` plus `byte` bytes; panics outside the span.
    fn at(&self, row: i32, byte: isize, len: usize) -> isize {
        let off = row as isize * self.stride + byte;
        assert!(
            off >= self.lo && off + len as isize <= self.hi,
            "DIB access out of bounds: row {row}, byte {byte}, len {len}"
        );
        off
    }

    /// Copies `out.len()` bytes starting `byte` bytes into row `row`.
    pub fn read_bytes(&self, row: i32, byte: isize, out: &mut [u8]) {
        if out.is_empty() {
            return;
        }
        let off = self.at(row, byte, out.len());
        // SAFETY: `at` checked the range against the span `new` was given.
        unsafe { ptr::copy(self.base.offset(off), out.as_mut_ptr(), out.len()) }
    }

    /// Reads `out.len()` 32-bit pixels starting at pixel `x` of row `row`.
    pub fn read32(&self, row: i32, x: i32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        let off = self.at(row, x as isize * 4, out.len() * 4);
        // SAFETY: as in read_bytes; byte copies need no alignment.
        unsafe {
            ptr::copy(
                self.base.offset(off),
                out.as_mut_ptr().cast::<u8>(),
                out.len() * 4,
            )
        }
    }

    /// Writes `data` as 32-bit pixels starting at pixel `x` of row `row`.
    pub fn write32(&self, row: i32, x: i32, data: &[u32]) {
        if data.is_empty() {
            return;
        }
        let off = self.at(row, x as isize * 4, data.len() * 4);
        // SAFETY: as in read_bytes.
        unsafe {
            ptr::copy(
                data.as_ptr().cast::<u8>(),
                self.base.offset(off),
                data.len() * 4,
            )
        }
    }

    pub fn get32(&self, row: i32, x: i32) -> u32 {
        let mut v = [0];
        self.read32(row, x, &mut v);
        v[0]
    }

    pub fn set32(&self, row: i32, x: i32, v: u32) {
        self.write32(row, x, &[v]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_up_span() {
        let mut mem = vec![0u8; 3 * 8];
        // Bottom-up: the top row is the last one in memory.
        let top = unsafe { mem.as_mut_ptr().add(16) };
        let s = unsafe { Surface::new(top, -8, 3) };
        s.set32(0, 1, 0x11223344);
        s.set32(2, 0, 0xaabbccdd);
        assert_eq!(&mem[20..24], &0x11223344u32.to_ne_bytes());
        assert_eq!(&mem[0..4], &0xaabbccddu32.to_ne_bytes());
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn rejects_rows_past_the_end() {
        let mut mem = vec![0u8; 16];
        let s = unsafe { Surface::new(mem.as_mut_ptr(), 8, 2) };
        s.get32(2, 0);
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn rejects_bytes_past_the_end() {
        let mut mem = vec![0u8; 16];
        let s = unsafe { Surface::new(mem.as_mut_ptr(), 8, 2) };
        s.get32(1, 1);
        s.get32(1, 2);
    }
}
