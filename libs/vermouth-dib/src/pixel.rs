//! Per-pixel arithmetic shared by the primitives, bit for bit as in
//! dlls/win32u/dibdrv/primitives.c (including where channel sums carry into
//! the next channel).

use crate::sys::*;

/// Applies binary raster operation `op` (R2_*) to destination `d` with
/// source/pen `s`. Unknown operations leave the destination alone, as the C
/// switch statements do.
#[inline]
pub fn rop2(op: u32, d: u32, s: u32) -> u32 {
    match op {
        R2_BLACK => 0,
        R2_NOTMERGEPEN => !(d | s),
        R2_MASKNOTPEN => d & !s,
        R2_NOTCOPYPEN => !s,
        R2_MASKPENNOT => !d & s,
        R2_NOT => !d,
        R2_XORPEN => d ^ s,
        R2_NOTMASKPEN => !(d & s),
        R2_MASKPEN => d & s,
        R2_NOTXORPEN => !(d ^ s),
        R2_MERGENOTPEN => d | !s,
        R2_COPYPEN => s,
        R2_MERGEPENNOT => !d | s,
        R2_MERGEPEN => d | s,
        R2_WHITE => !0,
        _ => d,
    }
}

/// The raster operation a StretchBlt mode combines rows with.
pub fn stretch_rop(mode: i32) -> u32 {
    match mode as u32 {
        STRETCH_ORSCANS => R2_MERGEPEN,
        STRETCH_ANDSCANS => R2_MASKPEN,
        _ => R2_COPYPEN,
    }
}

/// COLORREF (0x00BBGGRR) to an 8888 pixel (0x00RRGGBB) and back.
#[inline]
pub fn swap_rb(c: u32) -> u32 {
    ((c >> 16) & 0xff) | (c & 0xff00) | ((c << 16) & 0xff0000)
}

const FIELD_MASKS: [u32; 33] = {
    let mut m = [0xffu32; 33];
    m[0] = 0;
    let mut i = 1;
    while i < 8 {
        m[i] = (0xff00 >> i) & 0xff;
        i += 1;
    }
    m
};

/// Expands the colour field of `len` bits at `shift` to 8 bits.
#[inline]
pub fn get_field(field: u32, shift: i32, len: i32) -> u32 {
    let shift = shift - (8 - len);
    let mut f = if shift < 0 {
        field.wrapping_shl((-shift) as u32)
    } else {
        field.wrapping_shr(shift as u32)
    };
    f &= FIELD_MASKS[len.clamp(0, 32) as usize];
    f | f.wrapping_shr(len as u32)
}

/// Narrows an 8-bit channel to the field of `len` bits at `shift`.
#[inline]
pub fn put_field(field: u32, shift: i32, len: i32) -> u32 {
    let shift = shift - (8 - len);
    let f = field & FIELD_MASKS[len.clamp(0, 32) as usize];
    if shift < 0 {
        f.wrapping_shr((-shift) as u32)
    } else {
        f.wrapping_shl(shift as u32)
    }
}

/// The colour layout of a 16-, 24- or 32-bpp DIB: where its red, green and
/// blue fields are.
#[derive(Clone, Copy, Debug)]
pub struct Masks {
    pub masks: [u32; 3],
    shift: [i32; 3],
    len: [i32; 3],
}

impl Masks {
    /// 0x00RRGGBB, the layout of 24-bpp pixels read as little-endian values.
    pub const RGB888: Masks = Masks {
        masks: [0xff0000, 0x00ff00, 0x0000ff],
        shift: [16, 8, 0],
        len: [8, 8, 8],
    };

    /// 16-bpp BI_RGB.
    pub const RGB555: Masks = Masks {
        masks: [0x7c00, 0x03e0, 0x001f],
        shift: [10, 5, 0],
        len: [5, 5, 5],
    };

    pub fn of(i: &dib_info) -> Masks {
        // init_dib_info() sets no masks for 24 bpp; the bytes are B, G, R.
        if i.bit_count == 24 {
            return Masks::RGB888;
        }
        Masks {
            masks: [i.red_mask, i.green_mask, i.blue_mask],
            shift: [i.red_shift, i.green_shift, i.blue_shift],
            len: [i.red_len, i.green_len, i.blue_len],
        }
    }

    /// A pixel as 0x00RRGGBB.
    #[inline]
    pub fn decode(&self, p: u32) -> u32 {
        get_field(p, self.shift[0], self.len[0]) << 16
            | get_field(p, self.shift[1], self.len[1]) << 8
            | get_field(p, self.shift[2], self.len[2])
    }

    /// rgb_to_pixel_masks(): each argument's low 8 bits form a channel.
    #[inline]
    pub fn encode(&self, r: u32, g: u32, b: u32) -> u32 {
        put_field(r, self.shift[0], self.len[0])
            | put_field(g, self.shift[1], self.len[1])
            | put_field(b, self.shift[2], self.len[2])
    }

    /// encode() of a 0x00RRGGBB value.
    #[inline]
    pub fn encode_rgb(&self, rgb: u32) -> u32 {
        self.encode(rgb >> 16, rgb >> 8, rgb)
    }
}

/// blend_rgb(): source over an RGB destination; returns 0x00RRGGBB, with
/// carries between channels as in C.
#[inline]
pub fn blend_rgb(dst_r: u8, dst_g: u8, dst_b: u8, src: u32, blend: &BLENDFUNCTION) -> u32 {
    let alpha = blend.SourceConstantAlpha as u32;
    if blend.AlphaFormat as u32 & AC_SRC_ALPHA != 0 {
        let scale = |c: u32| (((c & 0xff) * alpha + 127) / 255) & 0xff;
        let (sb, sg, sr, a) = (
            scale(src),
            scale(src >> 8),
            scale(src >> 16),
            scale(src >> 24),
        );
        let inv = |c: u8| (c as u32 * (255 - a) + 127) / 255;
        return (sb + inv(dst_b)) | (sg + inv(dst_g)) << 8 | (sr + inv(dst_r)) << 16;
    }
    blend_color(dst_b, src as u8, alpha) as u32
        | (blend_color(dst_g, (src >> 8) as u8, alpha) as u32) << 8
        | (blend_color(dst_r, (src >> 16) as u8, alpha) as u32) << 16
}

#[inline]
pub fn blend_color(dst: u8, src: u8, alpha: u32) -> u8 {
    ((src as u32 * alpha + dst as u32 * (255 - alpha) + 127) / 255) as u8
}

#[inline]
pub fn blend_argb_constant_alpha(dst: u32, src: u32, alpha: u32) -> u32 {
    blend_color(dst as u8, src as u8, alpha) as u32
        | (blend_color((dst >> 8) as u8, (src >> 8) as u8, alpha) as u32) << 8
        | (blend_color((dst >> 16) as u8, (src >> 16) as u8, alpha) as u32) << 16
        | (blend_color((dst >> 24) as u8, (src >> 24) as u8, alpha) as u32) << 24
}

#[inline]
pub fn blend_argb_no_src_alpha(dst: u32, src: u32, alpha: u32) -> u32 {
    blend_color(dst as u8, src as u8, alpha) as u32
        | (blend_color((dst >> 8) as u8, (src >> 8) as u8, alpha) as u32) << 8
        | (blend_color((dst >> 16) as u8, (src >> 16) as u8, alpha) as u32) << 16
        | (blend_color((dst >> 24) as u8, 255, alpha) as u32) << 24
}

#[inline]
fn over(b: u32, g: u32, r: u32, alpha: u32, dst: u32) -> u32 {
    let inv = |c: u32| ((c & 0xff) * (255 - alpha) + 127) / 255;
    (b + inv(dst))
        | (g + inv(dst >> 8)) << 8
        | (r + inv(dst >> 16)) << 16
        | (alpha + inv(dst >> 24)) << 24
}

/// Premultiplied source over destination.
#[inline]
pub fn blend_argb(dst: u32, src: u32) -> u32 {
    over(
        src & 0xff,
        (src >> 8) & 0xff,
        (src >> 16) & 0xff,
        src >> 24,
        dst,
    )
}

/// Premultiplied source scaled by a constant alpha, over destination.
#[inline]
pub fn blend_argb_alpha(dst: u32, src: u32, alpha: u32) -> u32 {
    let scale = |c: u32| (((c & 0xff) * alpha + 127) / 255) & 0xff;
    over(
        scale(src),
        scale(src >> 8),
        scale(src >> 16),
        scale(src >> 24),
        dst,
    )
}

/// One gradient channel: `len` steps from `c0` to `c1`, at step `pos`, in
/// the C code's unsigned 32-bit arithmetic.
#[inline]
fn gradient_channel(c0: u16, c1: u16, pos: u32, len: u32) -> u32 {
    ((c0 as u32)
        .wrapping_mul(len.wrapping_sub(pos))
        .wrapping_add((c1 as u32).wrapping_mul(pos))
        / len
        / 256)
        & 0xff
}

/// A pixel `pos` of `len` along a rectangle gradient from `v[0]` to `v[1]`.
pub fn gradient_rgb_8888(v: &[TRIVERTEX], pos: u32, len: u32) -> u32 {
    let r = gradient_channel(v[0].Red, v[1].Red, pos, len);
    let g = gradient_channel(v[0].Green, v[1].Green, pos, len);
    let b = gradient_channel(v[0].Blue, v[1].Blue, pos, len);
    let a = gradient_channel(v[0].Alpha, v[1].Alpha, pos, len);
    a << 24 | r << 16 | g << 8 | b
}

/// edge_coord() from dibdrv.h: x of the edge (x1,y1)-(x2,y2) at row y.
pub fn edge_coord(y: i32, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
    if x2 > x1 {
        x2.wrapping_add((y.wrapping_sub(y2)).wrapping_mul(x2 - x1) / (y2 - y1))
    } else {
        x1.wrapping_add((y.wrapping_sub(y1)).wrapping_mul(x2 - x1) / (y2 - y1))
    }
}

pub fn triangle_det(v: &[TRIVERTEX]) -> i32 {
    (v[2].y - v[1].y)
        .wrapping_mul(v[2].x - v[0].x)
        .wrapping_sub((v[2].x - v[1].x).wrapping_mul(v[2].y - v[0].y))
}

/// The left and right limits of the triangle on row `y`, within `rc`.
pub fn triangle_coords(v: &[TRIVERTEX], rc: &RECT, y: i32) -> (i32, i32) {
    let x1 = if y < v[1].y {
        edge_coord(y, v[0].x, v[0].y, v[1].x, v[1].y)
    } else {
        edge_coord(y, v[1].x, v[1].y, v[2].x, v[2].y)
    };
    let x2 = edge_coord(y, v[0].x, v[0].y, v[2].x, v[2].y);
    (rc.left.max(x1.min(x2)), rc.right.min(x1.max(x2)))
}

/// triangle_weights(): the barycentric weights of (x, y) for vertices 0 and
/// 1, computed in int and widened, as the C code does.
pub fn triangle_weights(v: &[TRIVERTEX], x: i32, y: i32) -> (i64, i64) {
    let l1 = (v[1].y - v[2].y)
        .wrapping_mul(x.wrapping_sub(v[2].x))
        .wrapping_sub((v[1].x - v[2].x).wrapping_mul(y.wrapping_sub(v[2].y))) as i64;
    let l2 = (v[2].y - v[0].y)
        .wrapping_mul(x.wrapping_sub(v[2].x))
        .wrapping_sub((v[2].x - v[0].x).wrapping_mul(y.wrapping_sub(v[2].y))) as i64;
    (l1, l2)
}

/// One triangle gradient channel, before the final division.
#[inline]
pub fn triangle_channel(c: [u16; 3], l1: i64, l2: i64, det: i64) -> i64 {
    (c[0] as i64 * l1 + c[1] as i64 * l2 + c[2] as i64 * (det - l1 - l2)) / det
}

/// A pixel of a triangle gradient, from barycentric weights.
pub fn gradient_triangle_8888(v: &[TRIVERTEX], x: i32, y: i32, det: i32) -> u32 {
    let (l1, l2) = triangle_weights(v, x, y);
    let ch = |c| (triangle_channel(c, l1, l2, det as i64) / 256) as u8 as u32;
    let r = ch([v[0].Red, v[1].Red, v[2].Red]);
    let g = ch([v[0].Green, v[1].Green, v[2].Green]);
    let b = ch([v[0].Blue, v[1].Blue, v[2].Blue]);
    let a = ch([v[0].Alpha, v[1].Alpha, v[2].Alpha]);
    a << 24 | r << 16 | g << 8 | b
}

const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

#[inline]
fn bayer(x: u32, y: u32) -> u32 {
    BAYER_4X4[(y % 4) as usize][(x % 4) as usize] as u32
}

/// A 7-bit channel plus dither, narrowed to 5 bits and clamped.
#[inline]
fn dither_5(c7: i32) -> u32 {
    (c7 / 16).clamp(0, 31) as u32
}

/// gradient_rgb_555(): a dithered 555 pixel `pos` of `len` along a
/// rectangle gradient, at (x, y).
pub fn gradient_rgb_555(v: &[TRIVERTEX], pos: u32, len: u32, x: u32, y: u32) -> u32 {
    let d = bayer(x, y);
    let ch = |c0: u16, c1: u16| {
        let c = (c0 as u32)
            .wrapping_mul(len.wrapping_sub(pos))
            .wrapping_add((c1 as u32).wrapping_mul(pos))
            / len
            / 128;
        dither_5(c.wrapping_add(d) as i32)
    };
    ch(v[0].Red, v[1].Red) << 10 | ch(v[0].Green, v[1].Green) << 5 | ch(v[0].Blue, v[1].Blue)
}

/// gradient_triangle_555(): a dithered 555 pixel of a triangle gradient.
pub fn gradient_triangle_555(v: &[TRIVERTEX], x: i32, y: i32, det: i32) -> u32 {
    let (l1, l2) = triangle_weights(v, x, y);
    let d = bayer(x as u32, y as u32) as i64;
    let ch = |c| dither_5((triangle_channel(c, l1, l2, det as i64) / 128 + d) as i32);
    ch([v[0].Red, v[1].Red, v[2].Red]) << 10
        | ch([v[0].Green, v[1].Green, v[2].Green]) << 5
        | ch([v[0].Blue, v[1].Blue, v[2].Blue])
}

/// One antialiased text channel (aa_color in the C code).
#[inline]
fn aa_color(dst: u8, text: u8, min_comp: u8, max_comp: u8) -> u8 {
    if dst == text {
        return dst;
    }
    let (dst, text) = (dst as u32, text as u32);
    if dst > text {
        let diff = dst - text;
        let range = (max_comp as u32).wrapping_sub(text);
        text.wrapping_add(diff.wrapping_mul(range) / (0xff - text)) as u8
    } else {
        let diff = text - dst;
        let range = text.wrapping_sub(min_comp as u32);
        text.wrapping_sub(diff.wrapping_mul(range) / text) as u8
    }
}

/// An antialiased text pixel over `dst`; the result has no alpha.
pub fn aa_rgb(dst: u32, text: u32, r: &intensity_range) -> u32 {
    aa_color(dst as u8, text as u8, r.b_min, r.b_max) as u32
        | (aa_color((dst >> 8) as u8, (text >> 8) as u8, r.g_min, r.g_max) as u32) << 8
        | (aa_color((dst >> 16) as u8, (text >> 16) as u8, r.r_min, r.r_max) as u32) << 16
}

#[inline]
fn blend_color_gamma(dst: u8, text: u8, alpha: u8, ramp: &font_gamma_ramp) -> u8 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return text;
    }
    if dst == text {
        return dst;
    }
    ramp.encode[blend_color(
        ramp.decode[dst as usize],
        ramp.decode[text as usize],
        alpha as u32,
    ) as usize]
}

/// A subpixel (ClearType) text pixel over `dst`; the result has no alpha.
pub fn blend_subpixel(dst: u32, text: u32, alpha: u32, ramp: Option<&font_gamma_ramp>) -> u32 {
    let (r, g, b) = ((dst >> 16) as u8, (dst >> 8) as u8, dst as u8);
    match ramp {
        Some(ramp) if ramp.gamma != 1000 => {
            (blend_color_gamma(r, (text >> 16) as u8, (alpha >> 16) as u8, ramp) as u32) << 16
                | (blend_color_gamma(g, (text >> 8) as u8, (alpha >> 8) as u8, ramp) as u32) << 8
                | blend_color_gamma(b, text as u8, alpha as u8, ramp) as u32
        }
        _ => {
            (blend_color(r, (text >> 16) as u8, (alpha >> 16) & 0xff) as u32) << 16
                | (blend_color(g, (text >> 8) as u8, (alpha >> 8) & 0xff) as u32) << 8
                | blend_color(b, text as u8, alpha & 0xff) as u32
        }
    }
}

/// Bilinear interpolation of one channel, in single-precision float as the
/// C code does it.
#[inline]
pub fn bilinear(c00: u8, c01: u8, c10: u8, c11: u8, dx: f32, dy: f32) -> u8 {
    let lerp = |a: u8, b: u8, d: f32| -> u8 {
        (a as f32 + (b as i32 - a as i32) as f32 * d + 0.5f32) as u8
    };
    lerp(lerp(c00, c01, dx), lerp(c10, c11, dx), dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_masks_match_c() {
        assert_eq!(
            &FIELD_MASKS[..9],
            &[0, 0x80, 0xc0, 0xe0, 0xf0, 0xf8, 0xfc, 0xfe, 0xff]
        );
        assert!(FIELD_MASKS[9..].iter().all(|&m| m == 0xff));
    }

    #[test]
    fn fields_round_trip() {
        // 565: 8-bit channels narrow and widen as the C code does.
        let m = Masks {
            masks: [0xf800, 0x07e0, 0x001f],
            shift: [11, 5, 0],
            len: [5, 6, 5],
        };
        assert_eq!(m.encode(0xff, 0x80, 0x08), 0xf800 | (0x20 << 5) | 0x01);
        assert_eq!(m.decode(0xffff), 0xffffff);
    }

    #[test]
    fn fields_expand() {
        // 555 red 0x1f at shift 10 -> 0xff; 565 green 0x20 at shift 5 -> 0x82.
        assert_eq!(get_field(0x7c00, 10, 5), 0xff);
        assert_eq!(get_field(0x20 << 5, 5, 6), 0x82);
        assert_eq!(get_field(0xab_0000, 16, 8), 0xab);
    }

    #[test]
    fn rops() {
        let (d, s) = (0b1100, 0b1010);
        assert_eq!(rop2(R2_XORPEN, d, s), 0b0110);
        assert_eq!(rop2(R2_MASKPENNOT, d, s), !d & s);
        assert_eq!(rop2(R2_NOP, d, s), d);
        assert_eq!(rop2(99, d, s), d);
    }

    #[test]
    fn blend_carries_like_c() {
        // A non-premultiplied source (colour > alpha) carries into the next
        // channel; C does the same.
        assert_eq!(blend_argb(0, 0x00_00_00_ff), 0xff);
        let c = 255 + 127u32;
        assert_eq!(
            blend_argb(0xffff_ffff, 0x80_ff_ff_ff),
            c | c << 8 | c << 16 | 255 << 24
        );
    }
}
