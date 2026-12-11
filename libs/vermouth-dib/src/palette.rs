//! The palette-format primitives of the DIB engine that differ from the
//! direct-colour ones: colours become colour-table indices by nearest
//! match, and gradients and brushes dither with Bayer matrices.
//!
//! As in prim.rs, each function is a port of its namesake in
//! dlls/win32u/dibdrv/primitives.c and produces the same pixels.

use crate::pixel::*;
use crate::prim::{Dib, gradient_dithered, halftone_with, pad_row, rgbquad_to_8888, width};
use crate::surface::Surface;
use crate::sys::*;

const BAYER_8X8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

#[rustfmt::skip]
const BAYER_16X16: [[u8; 16]; 16] = [
    [  0, 128,  32, 160,   8, 136,  40, 168,   2, 130,  34, 162,  10, 138,  42, 170],
    [192,  64, 224,  96, 200,  72, 232, 104, 194,  66, 226,  98, 202,  74, 234, 106],
    [ 48, 176,  16, 144,  56, 184,  24, 152,  50, 178,  18, 146,  58, 186,  26, 154],
    [240, 112, 208,  80, 248, 120, 216,  88, 242, 114, 210,  82, 250, 122, 218,  90],
    [ 12, 140,  44, 172,   4, 132,  36, 164,  14, 142,  46, 174,   6, 134,  38, 166],
    [204,  76, 236, 108, 196,  68, 228, 100, 206,  78, 238, 110, 198,  70, 230, 102],
    [ 60, 188,  28, 156,  52, 180,  20, 148,  62, 190,  30, 158,  54, 182,  22, 150],
    [252, 124, 220,  92, 244, 116, 212,  84, 254, 126, 222,  94, 246, 118, 214,  86],
    [  3, 131,  35, 163,  11, 139,  43, 171,   1, 129,  33, 161,   9, 137,  41, 169],
    [195,  67, 227,  99, 203,  75, 235, 107, 193,  65, 225,  97, 201,  73, 233, 105],
    [ 51, 179,  19, 147,  59, 187,  27, 155,  49, 177,  17, 145,  57, 185,  25, 153],
    [243, 115, 211,  83, 251, 123, 219,  91, 241, 113, 209,  81, 249, 121, 217,  89],
    [ 15, 143,  47, 175,   7, 135,  39, 167,  13, 141,  45, 173,   5, 133,  37, 165],
    [207,  79, 239, 111, 199,  71, 231, 103, 205,  77, 237, 109, 197,  69, 229, 101],
    [ 63, 191,  31, 159,  55, 183,  23, 151,  61, 189,  29, 157,  53, 181,  21, 149],
    [255, 127, 223,  95, 247, 119, 215,  87, 253, 125, 221,  93, 245, 117, 213,  85],
];

/// rgb_to_pixel_colortable(): the index of the closest colour (squared
/// distance in RGB), the first one on ties.
pub fn rgb_to_index(colors: &[RGBQUAD], r: u8, g: u8, b: u8) -> u32 {
    let mut best = 0;
    let mut best_diff = u32::MAX;
    for (i, c) in colors.iter().enumerate() {
        let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2) as u32;
        let diff = d(r, c.rgbRed) + d(g, c.rgbGreen) + d(b, c.rgbBlue);
        if diff == 0 {
            return i as u32;
        }
        if diff < best_diff {
            best_diff = diff;
            best = i as u32;
        }
    }
    best
}

pub fn rgbquad_to_index(colors: &[RGBQUAD], q: &RGBQUAD) -> u32 {
    rgb_to_index(colors, q.rgbRed, q.rgbGreen, q.rgbBlue)
}

/// rgb_lookup_colortable(): rgb_to_index() of the centre of the 5-bit cell
/// holding the colour. The C code caches these; the result is the same.
pub fn rgb_to_index_5bit(colors: &[RGBQUAD], r: u32, g: u32, b: u32) -> u32 {
    let c = |v: u32| (v as u8 & 0xf8) | 4;
    rgb_to_index(colors, c(r), c(g), c(b))
}

/// FILTER_DIBINDEX: a colour-table entry that is a DIBINDEX() value
/// (0x10ff in the high word) stands for that index itself.
pub fn filter_dibindex(q: &RGBQUAD, other: impl FnOnce() -> u32) -> u32 {
    if q.rgbRed == 0xff && q.rgbReserved == 0x10 {
        q.rgbBlue as u32 | (q.rgbGreen as u32) << 8
    } else {
        other()
    }
}

/// The colour of index `i` in `dib`'s table as 0x00RRGGBB; black past the
/// end, where the C code would read beyond the table.
fn index_rgb(dib: &Dib, i: u32) -> u32 {
    dib.colors.get(i as usize).map_or(0, rgbquad_to_8888)
}

pub fn colorref_to_pixel(dib: &Dib, color: u32) -> u32 {
    rgb_to_index(
        dib.colors,
        color as u8,
        (color >> 8) as u8,
        (color >> 16) as u8,
    )
}

pub fn pixel_to_colorref(dib: &Dib, pixel: u32) -> u32 {
    let i = dib.info;
    if !i.color_table.is_null() && pixel >= i.color_table_size {
        return 0;
    }
    swap_rb(index_rgb(dib, pixel))
}

/// blend_rects_8: AlphaBlend onto a palette DIB, back through the table.
pub fn blend_rects(dst: &Dib, rects: &[RECT], src: &Dib, offset: &POINT, blend: &BLENDFUNCTION) {
    for rc in rects {
        let w = width(rc).max(0) as usize;
        let (mut s, mut d) = (vec![0u32; w], vec![0u32; w]);
        for y in rc.top..rc.bottom {
            src.read(rc.left + offset.x, y + offset.y, &mut s);
            dst.read(rc.left, y, &mut d);
            for (dp, &sp) in d.iter_mut().zip(s.iter()) {
                let rgb = index_rgb(dst, *dp);
                let v = blend_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, sp, blend);
                *dp = rgb_to_index_5bit(dst.colors, v >> 16, v >> 8, v);
            }
            dst.write(rc.left, y, &d);
        }
    }
}

#[inline]
fn bayer_16(x: u32, y: u32) -> u32 {
    BAYER_16X16[(y % 16) as usize][(x % 16) as usize] as u32
}

/// gradient_rgb_8(): a rectangle gradient pixel dithered to the 0, 127,
/// 254 grid of each channel, then matched against the table.
fn gradient_rgb_8(dib: &Dib, v: &[TRIVERTEX], pos: u32, len: u32, x: u32, y: u32) -> u32 {
    let d = bayer_16(x, y);
    let ch = |c0: u16, c1: u16| {
        let c = (c0 as u32)
            .wrapping_mul(len.wrapping_sub(pos))
            .wrapping_add((c1 as u32).wrapping_mul(pos))
            / len
            / 128;
        (c.wrapping_add(d) / 256) as u8
    };
    let (r, g, b) = (
        ch(v[0].Red, v[1].Red),
        ch(v[0].Green, v[1].Green),
        ch(v[0].Blue, v[1].Blue),
    );
    rgb_to_index(
        dib.colors,
        r.wrapping_mul(127),
        g.wrapping_mul(127),
        b.wrapping_mul(127),
    )
}

/// gradient_triangle_8(): as gradient_rgb_8, for a triangle.
fn gradient_triangle_8(dib: &Dib, v: &[TRIVERTEX], x: i32, y: i32, det: i32) -> u32 {
    let d = bayer_16(x as u32, y as u32) as i64;
    let (l1, l2) = triangle_weights(v, x, y);
    let ch = |c: [u16; 3]| ((triangle_channel(c, l1, l2, det as i64) / 128 + d) / 256) as u8;
    let r = ch([v[0].Red, v[1].Red, v[2].Red]);
    let g = ch([v[0].Green, v[1].Green, v[2].Green]);
    let b = ch([v[0].Blue, v[1].Blue, v[2].Blue]);
    rgb_to_index(
        dib.colors,
        r.wrapping_mul(127),
        g.wrapping_mul(127),
        b.wrapping_mul(127),
    )
}

pub fn gradient_rect(dib: &Dib, rc: &RECT, v: &[TRIVERTEX], mode: u32) -> bool {
    gradient_dithered(
        dib,
        rc,
        v,
        mode,
        16,
        |pos, len, x, y| gradient_rgb_8(dib, v, pos, len, x, y),
        |x, y, det| gradient_triangle_8(dib, v, x, y, det),
    )
}

/// draw_glyph_8: palette text is not antialiased; the glyph holds 0 or 16.
pub fn draw_glyph(dst: &Dib, rc: &RECT, glyph: &Dib, origin: &POINT, text_pixel: u32) {
    let w = width(rc).max(0) as usize;
    let (mut d, mut g) = (vec![0u32; w], vec![0u32; w]);
    for i in 0..rc.bottom - rc.top {
        glyph.read(origin.x, origin.y + i, &mut g);
        dst.read(rc.left, rc.top + i, &mut d);
        for (p, &a) in d.iter_mut().zip(g.iter()) {
            if a >= 16 {
                *p = text_pixel;
            }
        }
        dst.write(rc.left, rc.top + i, &d);
    }
}

/// color_tables_match(): both DIBs use the default table, or their tables
/// agree on the `1 << bpp` entries of `d1`'s depth.
fn color_tables_match(d1: &Dib, d2: &Dib) -> bool {
    let (t1, t2) = (d1.info.color_table, d2.info.color_table);
    if t1.is_null() || t2.is_null() {
        return t1.is_null() && t2.is_null();
    }
    let n = 1usize << d1.info.bit_count;
    let eq = |a: &RGBQUAD, b: &RGBQUAD| {
        (a.rgbBlue, a.rgbGreen, a.rgbRed, a.rgbReserved)
            == (b.rgbBlue, b.rgbGreen, b.rgbRed, b.rgbReserved)
    };
    let (a, b) = (
        &d1.colors[..n.min(d1.colors.len())],
        &d2.colors[..n.min(d2.colors.len())],
    );
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| eq(x, y))
}

/// convert_to_8: copies `src_rect` of any DIB into the top-left of an
/// 8-bpp DIB. Direct colours go through the 5-bit lookup; palette colours
/// are matched exactly, per source table entry.
pub fn convert_to(dst: &Dib, src: &Dib, src_rect: &RECT) {
    let w = width(src_rect).max(0);
    let si = src.info;
    let mut row = vec![0u32; w as usize];
    let map: Option<Vec<u32>> = match si.bit_count {
        8 if color_tables_match(dst, src) => None,
        8 | 4 | 1 => Some(
            (0..1usize << si.bit_count)
                .map(|k| {
                    let q = src.colors.get(k).copied().unwrap_or_default();
                    let index = || rgbquad_to_index(dst.colors, &q);
                    if si.bit_count == 1 {
                        filter_dibindex(&q, index)
                    } else {
                        index()
                    }
                })
                .collect(),
        ),
        _ => None,
    };
    let direct = si.bit_count > 8;
    let mut scratch = Vec::new();
    for (i, y) in (src_rect.top..src_rect.bottom).enumerate() {
        if direct {
            crate::prim::src_row_to_8888(src, src_rect.left, y, &mut row, &mut scratch);
            for p in row.iter_mut() {
                *p = rgb_to_index_5bit(dst.colors, *p >> 16, *p >> 8, *p);
            }
        } else {
            src.read(src_rect.left, y, &mut row);
            if let Some(map) = &map {
                row.iter_mut().for_each(|p| *p = map[*p as usize]);
            }
        }
        dst.write(0, i as i32, &row);
        pad_row(dst, i as i32, w);
    }
}

/// halftone_8: as the direct-colour halftone, reading colours through the
/// source table (entries past `color_table_size` are black, as in C) and
/// matching the result against the destination table.
pub fn halftone(dst: &Dib, dc: &bitblt_coords, src: &Dib, sc: &bitblt_coords) {
    let size = src.info.color_table_size;
    halftone_with(
        dst,
        dc,
        src,
        sc,
        |p| if p < size { index_rgb(src, p) } else { 0 },
        |r, g, b| rgb_to_index(dst.colors, r as u8, g as u8, b as u8),
    )
}

/// The AND and XOR masks raster operation `rop` gives pixel `s`
/// (get_rop_codes() applied to it): rop(d, s) == (d & and) ^ xor.
fn rop_and_xor(rop: u32, s: u32) -> (u32, u32) {
    let xor = rop2(rop, 0, s);
    (rop2(rop, !0, s) ^ xor, xor)
}

/// create_dither_masks_8: an 8x8 ordered dither of `color` over the 27
/// colours of the default 256-colour table that are 0, 0x80 or 0xff in each
/// channel (or near), combined with `rop`.
pub fn create_dither_masks(and: &Surface, xor: &Surface, rop: u32, color: u32) {
    const MAPPING: [u8; 27] = [
        0, 4, 252, 2, 6, 224, 250, 184, 254, 1, 5, 196, 3, 248, 228, 60, 188, 244, 249, 135, 253,
        39, 167, 231, 251, 191, 255,
    ];
    for (y, bayer) in BAYER_8X8.iter().enumerate() {
        let (mut a, mut o) = ([0u32; 8], [0u32; 8]);
        for x in 0..8 {
            let c = |v: u32| ((v & 0xff).div_ceil(2) + bayer[x] as u32) / 64;
            let pixel = MAPPING[(c(color) * 9 + c(color >> 8) * 3 + c(color >> 16)) as usize];
            (a[x], o[x]) = rop_and_xor(rop, pixel as u32);
        }
        and.write_px(y as i32, 0, 8, &a);
        xor.write_px(y as i32, 0, 8, &o);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(r: u8, g: u8, b: u8) -> RGBQUAD {
        RGBQUAD {
            rgbRed: r,
            rgbGreen: g,
            rgbBlue: b,
            rgbReserved: 0,
        }
    }

    #[test]
    fn nearest_prefers_exact_then_first() {
        let t = [q(0, 0, 0), q(10, 0, 0), q(10, 0, 0), q(255, 255, 255)];
        assert_eq!(rgb_to_index(&t, 10, 0, 0), 1);
        assert_eq!(rgb_to_index(&t, 9, 1, 0), 1);
        assert_eq!(rgb_to_index(&t, 200, 200, 200), 3);
        // The 5-bit lookup matches the cell centre: 0x0f -> 0x0c.
        assert_eq!(
            rgb_to_index_5bit(&[q(0, 0, 0), q(12, 12, 12)], 0x0f, 0x0f, 0x0f),
            1
        );
    }

    #[test]
    fn dibindex_entries_stand_for_themselves() {
        let e = RGBQUAD {
            rgbBlue: 7,
            rgbGreen: 0,
            rgbRed: 0xff,
            rgbReserved: 0x10,
        };
        assert_eq!(filter_dibindex(&e, || 99), 7);
        assert_eq!(filter_dibindex(&q(0xff, 0, 7), || 99), 99);
    }

    #[test]
    fn rop_masks_reproduce_the_rop() {
        for rop in 1..=16 {
            for (d, s) in [(0x0fu32, 0x35u32), (0xa5, 0x5a), (0, 0xff)] {
                let (a, x) = rop_and_xor(rop, s);
                assert_eq!((d & a) ^ x, rop2(rop, d, s), "rop {rop}");
            }
        }
    }
}
