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

    /// Copies `data` to `byte` bytes into row `row`.
    pub fn write_bytes(&self, row: i32, byte: isize, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let off = self.at(row, byte, data.len());
        // SAFETY: as in read_bytes.
        unsafe { ptr::copy(data.as_ptr(), self.base.offset(off), data.len()) }
    }

    /// Reads `out.len()` pixels of `bpp` bits (1, 4, 8, 16, 24 or 32)
    /// starting at pixel `x` of row `row`. Pixels of 16 bits and more are
    /// little-endian values; smaller ones are packed from the high bits of
    /// each byte, as DIBs store them.
    pub fn read_px(&self, row: i32, x: i32, bpp: i32, out: &mut [u32]) {
        match bpp {
            32 => self.read32(row, x, out),
            24 | 16 | 8 => {
                let n = (bpp / 8) as usize;
                let mut bytes = vec![0u8; out.len() * n];
                self.read_bytes(row, x as isize * n as isize, &mut bytes);
                for (p, c) in out.iter_mut().zip(bytes.chunks_exact(n)) {
                    *p = c.iter().rev().fold(0, |v, &b| v << 8 | b as u32);
                }
            }
            4 | 1 => {
                let Some((first, bytes)) = self.packed(row, x, bpp, out.len()) else {
                    return;
                };
                let bpp = bpp as usize;
                let mask = (1u32 << bpp) - 1;
                for (k, p) in out.iter_mut().enumerate() {
                    let bit = first + k * bpp;
                    *p = (bytes[bit / 8] as u32 >> (8 - bpp - bit % 8)) & mask;
                }
            }
            _ => panic!("unsupported depth {bpp}"),
        }
    }

    /// The bytes holding `n` packed pixels from pixel `x`, and the bit
    /// within the first byte where pixel `x` starts.
    fn packed(&self, row: i32, x: i32, bpp: i32, n: usize) -> Option<(usize, Vec<u8>)> {
        if n == 0 {
            return None;
        }
        let start = x as i64 * bpp as i64;
        let first = start.div_euclid(8);
        let end = (start + n as i64 * bpp as i64 + 7).div_euclid(8);
        let mut bytes = vec![0u8; (end - first) as usize];
        self.read_bytes(row, first as isize, &mut bytes);
        Some((start.rem_euclid(8) as usize, bytes))
    }

    /// Writes `data` as pixels of `bpp` bits (1, 4, 8, 16, 24 or 32)
    /// starting at pixel `x` of row `row`, dropping the bits above the
    /// depth. Packed pixels leave their neighbours in the same bytes alone.
    pub fn write_px(&self, row: i32, x: i32, bpp: i32, data: &[u32]) {
        match bpp {
            32 => self.write32(row, x, data),
            24 | 16 | 8 => {
                let n = (bpp / 8) as usize;
                let bytes: Vec<u8> = data
                    .iter()
                    .flat_map(|p| p.to_le_bytes().into_iter().take(n))
                    .collect();
                self.write_bytes(row, x as isize * n as isize, &bytes);
            }
            4 | 1 => {
                let Some((first, mut bytes)) = self.packed(row, x, bpp, data.len()) else {
                    return;
                };
                let bpp = bpp as usize;
                let mask = (1u8 << bpp) - 1;
                for (k, &p) in data.iter().enumerate() {
                    let bit = first + k * bpp;
                    let shift = 8 - bpp - bit % 8;
                    let b = &mut bytes[bit / 8];
                    *b = (*b & !(mask << shift)) | ((p as u8 & mask) << shift);
                }
                let start = (x as i64 * bpp as i64).div_euclid(8);
                self.write_bytes(row, start as isize, &bytes);
            }
            _ => panic!("unsupported depth {bpp}"),
        }
    }

    #[cfg(test)]
    pub fn get32(&self, row: i32, x: i32) -> u32 {
        let mut v = [0];
        self.read32(row, x, &mut v);
        v[0]
    }

    #[cfg(test)]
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

    #[test]
    fn packed_depths_round_trip() {
        let mut mem = vec![0u8; 12];
        let s = unsafe { Surface::new(mem.as_mut_ptr(), 12, 1) };
        s.write_px(0, 1, 24, &[0xff_112233, 0x445566]);
        assert_eq!(&mem[3..9], &[0x33, 0x22, 0x11, 0x66, 0x55, 0x44]);
        let mut out = [0; 2];
        s.read_px(0, 1, 24, &mut out);
        assert_eq!(out, [0x112233, 0x445566]);
        s.write_px(0, 5, 16, &[0xabcd_1234]);
        assert_eq!(&mem[10..12], &[0x34, 0x12]);
        s.read_px(0, 5, 16, &mut out[..1]);
        assert_eq!(out[0], 0x1234);
    }

    #[test]
    fn packed_depths_keep_neighbours() {
        let mut mem = vec![0xa5u8, 0x5a, 0xff, 0];
        let s = unsafe { Surface::new(mem.as_mut_ptr(), 4, 1) };
        // 4 bpp: pixel 1 is the low nibble of byte 0; pixels 3-4 straddle.
        s.write_px(0, 1, 4, &[0x3]);
        s.write_px(0, 3, 4, &[0xc, 0x1]);
        assert_eq!(&mem[..3], &[0xa3, 0x5c, 0x1f]);
        let mut out = [0; 3];
        s.read_px(0, 1, 4, &mut out);
        assert_eq!(out, [0x3, 0x5, 0xc]);
        // 1 bpp: bits 6..10 span bytes 0 and 1.
        s.write_px(0, 6, 1, &[0, 1, 0, 1]);
        assert_eq!(&mem[..2], &[0xa1, 0x5c]);
        s.read_px(0, 6, 1, &mut out);
        assert_eq!(out, [0, 1, 0]);
    }
}
