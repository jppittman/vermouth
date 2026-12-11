//! The direct-colour (16, 24 and 32 bpp) primitives of the DIB engine.
//!
//! Each function is a port of its namesake in
//! dlls/win32u/dibdrv/primitives.c and produces the same pixels. Coordinates
//! are relative to the DIB's visible rectangle (`dib_info.rect`), as there.
//! Pixel memory goes through [`Surface`], so nothing here can touch memory
//! outside a bitmap.

use crate::pixel::*;
use crate::surface::Surface;
use crate::sys::*;

/// A DIB: its description and its memory.
pub struct Dib<'a> {
    pub info: &'a dib_info,
    pub surf: Surface,
    /// The colour table to use for palette formats (the DIB's own, or the
    /// default one for its depth). Empty for other formats.
    pub colors: &'a [RGBQUAD],
}

impl Dib<'_> {
    pub(crate) fn row(&self, y: i32) -> i32 {
        self.info.rect.top + y
    }

    pub(crate) fn col(&self, x: i32) -> i32 {
        self.info.rect.left + x
    }

    /// Reads pixels `x..x + out.len()` of row `y`, each as its raw value.
    pub fn read(&self, x: i32, y: i32, out: &mut [u32]) {
        let bpp = self.info.bit_count;
        self.surf.read_px(self.row(y), self.col(x), bpp, out)
    }

    /// Writes raw pixel values from pixel `x` of row `y`, truncated to the
    /// DIB's depth.
    pub fn write(&self, x: i32, y: i32, data: &[u32]) {
        let bpp = self.info.bit_count;
        self.surf.write_px(self.row(y), self.col(x), bpp, data)
    }

    pub fn get(&self, x: i32, y: i32) -> u32 {
        let mut v = [0];
        self.read(x, y, &mut v);
        v[0]
    }

    pub fn set(&self, x: i32, y: i32, v: u32) {
        self.write(x, y, &[v])
    }

    /// Reads the bytes holding pixels `x..x + n` of row `y` for this DIB's
    /// depth, starting at the byte that holds pixel `x`.
    fn read_pixel_bytes(&self, x: i32, y: i32, n: i32, out: &mut Vec<u8>) {
        let bpp = self.info.bit_count as i64;
        let first = (self.col(x) as i64 * bpp) >> 3;
        let last = ((self.col(x) as i64 + n as i64) * bpp + 7) >> 3;
        out.resize((last - first).max(0) as usize, 0);
        self.surf.read_bytes(self.row(y), first as isize, out);
    }

    /// Whether this is the 0x00RRGGBB layout funcs_8888 handles.
    pub fn is_8888(&self) -> bool {
        is_8888(self.info)
    }

    fn is_555(&self) -> bool {
        let i = self.info;
        i.bit_count == 16 && i.red_mask == 0x7c00 && i.green_mask == 0x03e0 && i.blue_mask == 0x001f
    }
}

/// The test init_dib_info() uses to give a DIB funcs_8888.
pub fn is_8888(i: &dib_info) -> bool {
    i.bit_count == 32
        && i.red_mask == 0xff0000
        && i.green_mask == 0x00ff00
        && i.blue_mask == 0x0000ff
}

pub(crate) fn width(rc: &RECT) -> i32 {
    rc.right - rc.left
}

/// Pixel scratch rows, reused across the rows of one call.
#[derive(Default)]
struct Rows {
    a: Vec<u32>,
    b: Vec<u32>,
}

impl Rows {
    fn take(&mut self, n: i32) -> (&mut [u32], &mut [u32]) {
        let n = n.max(0) as usize;
        self.a.resize(n, 0);
        self.b.resize(n, 0);
        (&mut self.a[..], &mut self.b[..])
    }
}

pub fn solid_rects(dib: &Dib, rects: &[RECT], and: u32, xor: u32) {
    let mut rows = Rows::default();
    for rc in rects {
        let (row, _) = rows.take(width(rc));
        for y in rc.top..rc.bottom {
            if and != 0 {
                dib.read(rc.left, y, row);
                row.iter_mut().for_each(|p| *p = (*p & and) ^ xor);
            } else {
                row.fill(xor);
            }
            dib.write(rc.left, y, row);
        }
    }
}

pub fn solid_line(dib: &Dib, start: &POINT, p: &line_params, and: u32, xor: u32) {
    let (mut x, mut y) = (start.x, start.y);
    let mut err = p.err_start;
    for _ in 0..p.length {
        dib.set(x, y, (dib.get(x, y) & and) ^ xor);
        let minor = err + p.bias > 0;
        if minor {
            err += p.err_add_1;
        } else {
            err += p.err_add_2;
        }
        if p.x_major != 0 {
            x += p.x_inc;
            if minor {
                y += p.y_inc;
            }
        } else {
            y += p.y_inc;
            if minor {
                x += p.x_inc;
            }
        }
    }
}

/// calc_offset(): where a brush of `size` anchored at `origin` starts at `edge`.
fn calc_offset(edge: i32, size: i32, origin: i32) -> i32 {
    if edge - origin >= 0 {
        (edge - origin) % size
    } else {
        let off = (origin - edge) % size;
        if off != 0 { size - off } else { 0 }
    }
}

/// A brush pattern's AND and XOR masks: `width` x `height` pixels laid out
/// with the brush DIB's stride.
pub struct Pattern {
    pub width: i32,
    pub height: i32,
    pub and: Option<Surface>,
    pub xor: Surface,
    /// The brush's depth, which is the destination's.
    pub bpp: i32,
}

pub fn pattern_rects(dib: &Dib, rects: &[RECT], origin: &POINT, pat: &Pattern) {
    if pat.width <= 0 || pat.height <= 0 {
        return;
    }
    let mut rows = Rows::default();
    let (mut and_row, mut xor_row) = (
        vec![0u32; pat.width as usize],
        vec![0u32; pat.width as usize],
    );
    for rc in rects {
        let off_x = calc_offset(rc.left, pat.width, origin.x);
        let mut by = calc_offset(rc.top, pat.height, origin.y);
        let (row, _) = rows.take(width(rc));
        for y in rc.top..rc.bottom {
            pat.xor.read_px(by, 0, pat.bpp, &mut xor_row);
            if let Some(and) = &pat.and {
                and.read_px(by, 0, pat.bpp, &mut and_row);
                dib.read(rc.left, y, row);
                for (i, p) in row.iter_mut().enumerate() {
                    let bx = (off_x as usize + i) % pat.width as usize;
                    *p = (*p & and_row[bx]) ^ xor_row[bx];
                }
            } else {
                for (i, p) in row.iter_mut().enumerate() {
                    *p = xor_row[(off_x as usize + i) % pat.width as usize];
                }
            }
            dib.write(rc.left, y, row);
            by += 1;
            if by == pat.height {
                by = 0;
            }
        }
    }
}

pub fn copy_rect(dst: &Dib, rc: &RECT, src: &Dib, origin: &POINT, rop: u32, overlap: u32) {
    let w = width(rc);
    let h = rc.bottom - rc.top;
    let mut rows = Rows::default();
    let (s, d) = rows.take(w);
    // Rows go bottom-up when the destination is below an overlapping
    // source, so no source row is overwritten before it is read. Each row is
    // read whole before it is written, which covers horizontal overlap.
    let order: Box<dyn Iterator<Item = i32>> = if overlap & OVERLAP_BELOW != 0 {
        Box::new((0..h).rev())
    } else {
        Box::new(0..h)
    };
    for i in order {
        src.read(origin.x, origin.y + i, s);
        if rop == R2_COPYPEN {
            dst.write(rc.left, rc.top + i, s);
            continue;
        }
        dst.read(rc.left, rc.top + i, d);
        for (dp, sp) in d.iter_mut().zip(s.iter()) {
            *dp = rop2(rop, *dp, *sp);
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

/// Fills a pixel row from `src` pixels `x..x + out.len()` of row `y` as
/// 0x00RRGGBB, for any source format.
pub(crate) fn src_row_to_8888(src: &Dib, x: i32, y: i32, out: &mut [u32], scratch: &mut Vec<u8>) {
    let i = src.info;
    let n = out.len() as i32;
    match i.bit_count {
        32 => {
            src.read(x, y, out);
            if !src.is_8888() {
                for p in out.iter_mut() {
                    let v = *p;
                    *p = get_field(v, i.red_shift, i.red_len) << 16
                        | get_field(v, i.green_shift, i.green_len) << 8
                        | get_field(v, i.blue_shift, i.blue_len);
                }
            }
        }
        24 => {
            src.read_pixel_bytes(x, y, n, scratch);
            for (p, c) in out.iter_mut().zip(scratch.as_chunks::<3>().0) {
                *p = (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32;
            }
        }
        16 => {
            src.read_pixel_bytes(x, y, n, scratch);
            let (rs, gs, bs, rl, gl, bl) = if src.is_555() {
                (10, 5, 0, 5, 5, 5)
            } else {
                (
                    i.red_shift,
                    i.green_shift,
                    i.blue_shift,
                    i.red_len,
                    i.green_len,
                    i.blue_len,
                )
            };
            for (p, c) in out.iter_mut().zip(scratch.as_chunks::<2>().0) {
                let v = u16::from_ne_bytes([c[0], c[1]]) as u32;
                *p = get_field(v, rs, rl) << 16 | get_field(v, gs, gl) << 8 | get_field(v, bs, bl);
            }
        }
        8 | 4 | 1 => {
            src.read(x, y, out);
            for p in out.iter_mut() {
                *p = src.colors.get(*p as usize).map_or(0, rgbquad_to_8888);
            }
        }
        _ => out.fill(0),
    }
}

pub(crate) fn rgbquad_to_8888(q: &RGBQUAD) -> u32 {
    (q.rgbRed as u32) << 16 | (q.rgbGreen as u32) << 8 | q.rgbBlue as u32
}

/// convert_to_<format>: copies `src_rect` of any DIB into the top-left of a
/// 16-, 24- or 32-bpp DIB, zero-padding each row to the DIB's width.
pub fn convert_to(dst: &Dib, src: &Dib, src_rect: &RECT) {
    let w = width(src_rect);
    let m = Masks::of(dst.info);
    let si = src.info;
    // Same layout: copy the pixels as they are, alpha and all.
    let raw = si.bit_count == dst.info.bit_count && Masks::of(si).masks == m.masks;
    let mut row = vec![0u32; w.max(0) as usize];
    let mut scratch = Vec::new();
    for (i, y) in (src_rect.top..src_rect.bottom).enumerate() {
        if raw {
            src.read(src_rect.left, y, &mut row);
        } else {
            src_row_to_8888(src, src_rect.left, y, &mut row, &mut scratch);
            if !dst.is_8888() {
                row.iter_mut().for_each(|p| *p = m.encode_rgb(*p));
            }
        }
        dst.write(0, i as i32, &row);
        pad_row(dst, i as i32, w);
    }
}

/// Zeroes row `y` of `dst` from the end of its first `w` pixels to the end
/// of the DWORD-aligned row, as the C convert_to_* functions do.
pub(crate) fn pad_row(dst: &Dib, y: i32, w: i32) {
    let bpp = dst.info.bit_count as i64;
    let used = (w as i64 * bpp + 7) / 8;
    let aligned = (dst.info.width as i64 * bpp + 31) / 32 * 4;
    if aligned > used {
        let start = (dst.col(0) as i64 * bpp) / 8 + used;
        let zeros = vec![0u8; (aligned - used) as usize];
        dst.surf.write_bytes(dst.row(y), start as isize, &zeros);
    }
}

pub fn mask_rect(dst: &Dib, rc: &RECT, src: &Dib, origin: &POINT, rop: u32) {
    let m = Masks::of(dst.info);
    let colors = [0, 1].map(|k| {
        let q = src.colors.get(k).copied().unwrap_or_default();
        if dst.info.bit_count <= 8 {
            crate::palette::filter_dibindex(&q, || crate::palette::rgbquad_to_index(dst.colors, &q))
        } else {
            m.encode(q.rgbRed as u32, q.rgbGreen as u32, q.rgbBlue as u32)
        }
    });
    let w = width(rc);
    let mut bytes = Vec::new();
    let mut rows = Rows::default();
    let (d, _) = rows.take(w);
    // The C code starts at the byte holding the DIB-relative origin and
    // counts bits from origin.x alone; do the same.
    let pos0 = (origin.x & 7) as usize;
    for i in 0..rc.bottom - rc.top {
        let first = ((src.col(origin.x)) >> 3) as isize;
        bytes.resize((pos0 + w as usize).div_ceil(8), 0);
        src.surf
            .read_bytes(src.row(origin.y + i), first, &mut bytes);
        dst.read(rc.left, rc.top + i, d);
        for (k, p) in d.iter_mut().enumerate() {
            let pos = pos0 + k;
            let bit = (bytes[pos / 8] >> (7 - pos % 8)) & 1;
            *p = rop2(rop, *p, colors[bit as usize]);
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

pub fn blend_rects(dst: &Dib, rects: &[RECT], src: &Dib, offset: &POINT, blend: &BLENDFUNCTION) {
    let alpha = blend.SourceConstantAlpha as u32;
    let mut rows = Rows::default();
    for rc in rects {
        let (s, d) = rows.take(width(rc));
        for y in rc.top..rc.bottom {
            src.read(rc.left + offset.x, y + offset.y, s);
            dst.read(rc.left, y, d);
            for (dp, &sp) in d.iter_mut().zip(s.iter()) {
                *dp = if blend.AlphaFormat as u32 & AC_SRC_ALPHA != 0 {
                    if alpha == 255 {
                        blend_argb(*dp, sp)
                    } else {
                        blend_argb_alpha(*dp, sp, alpha)
                    }
                } else if src.info.compression as u32 == BI_RGB {
                    blend_argb_constant_alpha(*dp, sp, alpha)
                } else {
                    blend_argb_no_src_alpha(*dp, sp, alpha)
                };
            }
            dst.write(rc.left, y, d);
        }
    }
}

pub fn gradient_rect(dib: &Dib, rc: &RECT, v: &[TRIVERTEX], mode: u32) -> bool {
    let w = width(rc);
    let mut row = vec![0u32; w.max(0) as usize];
    match mode {
        GRADIENT_FILL_RECT_H => {
            let len = (v[1].x - v[0].x) as u32;
            for (x, p) in row.iter_mut().enumerate() {
                *p = gradient_rgb_8888(v, (rc.left + x as i32 - v[0].x) as u32, len);
            }
            // Like the C code, the first row is written even for an empty
            // rectangle.
            dib.write(rc.left, rc.top, &row);
            for y in rc.top + 1..rc.bottom {
                dib.write(rc.left, y, &row);
            }
        }
        GRADIENT_FILL_RECT_V => {
            let len = (v[1].y - v[0].y) as u32;
            for y in rc.top..rc.bottom {
                row.fill(gradient_rgb_8888(v, (y - v[0].y) as u32, len));
                dib.write(rc.left, y, &row);
            }
        }
        GRADIENT_FILL_TRIANGLE => {
            let det = triangle_det(v);
            if det == 0 {
                return false;
            }
            for y in rc.top..rc.bottom {
                let (left, right) = triangle_coords(v, rc, y);
                if right <= left {
                    continue;
                }
                let seg = &mut row[..(right - left) as usize];
                for (k, p) in seg.iter_mut().enumerate() {
                    *p = gradient_triangle_8888(v, left + k as i32, y, det);
                }
                dib.write(left, y, seg);
            }
        }
        _ => {}
    }
    true
}

pub fn draw_glyph(
    dst: &Dib,
    rc: &RECT,
    glyph: &Dib,
    origin: &POINT,
    text: u32,
    ranges: &[intensity_range; 17],
) {
    let w = width(rc);
    let mut rows = Rows::default();
    let (d, _) = rows.take(w);
    let mut g = Vec::new();
    for i in 0..rc.bottom - rc.top {
        glyph.read_pixel_bytes(origin.x, origin.y + i, w, &mut g);
        dst.read(rc.left, rc.top + i, d);
        for (p, &a) in d.iter_mut().zip(g.iter()) {
            if a <= 1 {
                continue;
            }
            *p = if a >= 16 {
                text
            } else {
                aa_rgb(*p, text, &ranges[a as usize])
            };
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

pub fn draw_subpixel_glyph(
    dst: &Dib,
    rc: &RECT,
    glyph: &Dib,
    origin: &POINT,
    text: u32,
    ramp: Option<&font_gamma_ramp>,
) {
    let mut rows = Rows::default();
    let (d, g) = rows.take(width(rc));
    for i in 0..rc.bottom - rc.top {
        glyph.read(origin.x, origin.y + i, g);
        dst.read(rc.left, rc.top + i, d);
        for (p, &a) in d.iter_mut().zip(g.iter()) {
            if a != 0 {
                *p = blend_subpixel(*p, text, a, ramp);
            }
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

/// blend_rects_32: AlphaBlend onto a 32-bpp DIB with arbitrary masks.
pub fn blend_rects_masks(
    dst: &Dib,
    rects: &[RECT],
    src: &Dib,
    offset: &POINT,
    blend: &BLENDFUNCTION,
) {
    let m = Masks::of(dst.info);
    let mut rows = Rows::default();
    for rc in rects {
        let (s, d) = rows.take(width(rc));
        for y in rc.top..rc.bottom {
            src.read(rc.left + offset.x, y + offset.y, s);
            dst.read(rc.left, y, d);
            for (dp, &sp) in d.iter_mut().zip(s.iter()) {
                let rgb = m.decode(*dp);
                let v = blend_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, sp, blend);
                *dp = m.encode_rgb(v);
            }
            dst.write(rc.left, y, d);
        }
    }
}

/// gradient_rect_32: as gradient_rect, without alpha, in the DIB's masks.
pub fn gradient_rect_masks(dib: &Dib, rc: &RECT, v: &[TRIVERTEX], mode: u32) -> bool {
    let m = Masks::of(dib.info);
    let px = |rgba: u32| m.encode_rgb(rgba & 0xffffff);
    let w = width(rc);
    let mut row = vec![0u32; w.max(0) as usize];
    match mode {
        GRADIENT_FILL_RECT_H => {
            let len = (v[1].x - v[0].x) as u32;
            for (x, p) in row.iter_mut().enumerate() {
                *p = px(gradient_rgb_8888(
                    v,
                    (rc.left + x as i32 - v[0].x) as u32,
                    len,
                ));
            }
            dib.write(rc.left, rc.top, &row);
            for y in rc.top + 1..rc.bottom {
                dib.write(rc.left, y, &row);
            }
        }
        GRADIENT_FILL_RECT_V => {
            let len = (v[1].y - v[0].y) as u32;
            for y in rc.top..rc.bottom {
                row.fill(px(gradient_rgb_8888(v, (y - v[0].y) as u32, len)));
                dib.write(rc.left, y, &row);
            }
        }
        GRADIENT_FILL_TRIANGLE => {
            let det = triangle_det(v);
            if det == 0 {
                return false;
            }
            for y in rc.top..rc.bottom {
                let (left, right) = triangle_coords(v, rc, y);
                if right <= left {
                    continue;
                }
                let seg = &mut row[..(right - left) as usize];
                for (k, p) in seg.iter_mut().enumerate() {
                    *p = px(gradient_triangle_8888(v, left + k as i32, y, det));
                }
                dib.write(left, y, seg);
            }
        }
        _ => {}
    }
    true
}

/// gradient_rect_555 and gradient_rect_16: gradients dithered to 555, then
/// widened into the DIB's masks for non-555 layouts.
pub fn gradient_rect_dither(dib: &Dib, rc: &RECT, v: &[TRIVERTEX], mode: u32) -> bool {
    let is_555 = dib.is_555();
    let m = Masks::of(dib.info);
    let px = |p: u32| {
        if is_555 {
            p
        } else {
            m.encode_rgb(Masks::RGB555.decode(p))
        }
    };
    gradient_dithered(
        dib,
        rc,
        v,
        mode,
        4,
        |pos, len, x, y| px(gradient_rgb_555(v, pos, len, x, y)),
        |x, y, det| px(gradient_triangle_555(v, x, y, det)),
    )
}

/// A gradient fill whose dither pattern repeats every `period` pixels in x
/// and y. `rect_px(pos, len, x, y)` gives a rectangle pixel and
/// `tri_px(x, y, det)` a triangle one. Like the C code, rectangles compute
/// one period of rows (or columns) and repeat it.
pub(crate) fn gradient_dithered(
    dib: &Dib,
    rc: &RECT,
    v: &[TRIVERTEX],
    mode: u32,
    period: i32,
    rect_px: impl Fn(u32, u32, u32, u32) -> u32,
    tri_px: impl Fn(i32, i32, i32) -> u32,
) -> bool {
    let w = width(rc).max(0) as usize;
    match mode {
        GRADIENT_FILL_RECT_H => {
            let len = (v[1].x - v[0].x) as u32;
            let mut rows = Vec::new();
            for (k, y) in (rc.top..rc.bottom).enumerate() {
                if k < period as usize {
                    let row: Vec<u32> = (0..w)
                        .map(|i| {
                            let x = rc.left + i as i32;
                            rect_px((x - v[0].x) as u32, len, x as u32, y as u32)
                        })
                        .collect();
                    rows.push(row);
                }
                dib.write(rc.left, y, &rows[k % period as usize]);
            }
        }
        GRADIENT_FILL_RECT_V => {
            let len = (v[1].y - v[0].y) as u32;
            let mut row = vec![0u32; w];
            for y in rc.top..rc.bottom {
                let pos = (y - v[0].y) as u32;
                let values: Vec<u32> = (0..period as u32)
                    .map(|x| rect_px(pos, len, x, y as u32))
                    .collect();
                for (k, p) in row.iter_mut().enumerate() {
                    *p = values[((rc.left + k as i32) as u32 % period as u32) as usize];
                }
                dib.write(rc.left, y, &row);
            }
        }
        GRADIENT_FILL_TRIANGLE => {
            let det = triangle_det(v);
            if det == 0 {
                return false;
            }
            for y in rc.top..rc.bottom {
                let (left, right) = triangle_coords(v, rc, y);
                if right <= left {
                    continue;
                }
                let seg: Vec<u32> = (left..right).map(|x| tri_px(x, y, det)).collect();
                dib.write(left, y, &seg);
            }
        }
        _ => {}
    }
    true
}

/// draw_glyph_32: as draw_glyph, blending in the DIB's masks.
pub fn draw_glyph_masks(
    dst: &Dib,
    rc: &RECT,
    glyph: &Dib,
    origin: &POINT,
    text_pixel: u32,
    ranges: &[intensity_range; 17],
) {
    let m = Masks::of(dst.info);
    let text = m.decode(text_pixel);
    let w = width(rc);
    let mut rows = Rows::default();
    let (d, _) = rows.take(w);
    let mut g = Vec::new();
    for i in 0..rc.bottom - rc.top {
        glyph.read_pixel_bytes(origin.x, origin.y + i, w, &mut g);
        dst.read(rc.left, rc.top + i, d);
        for (p, &a) in d.iter_mut().zip(g.iter()) {
            if a <= 1 {
                continue;
            }
            *p = if a >= 16 {
                text_pixel
            } else {
                m.encode_rgb(aa_rgb(m.decode(*p), text, &ranges[a as usize]))
            };
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

/// draw_subpixel_glyph_32: as draw_subpixel_glyph, in the DIB's masks.
pub fn draw_subpixel_glyph_masks(
    dst: &Dib,
    rc: &RECT,
    glyph: &Dib,
    origin: &POINT,
    text_pixel: u32,
    ramp: Option<&font_gamma_ramp>,
) {
    let m = Masks::of(dst.info);
    let text = m.decode(text_pixel);
    let mut rows = Rows::default();
    let (d, g) = rows.take(width(rc));
    for i in 0..rc.bottom - rc.top {
        glyph.read(origin.x, origin.y + i, g);
        dst.read(rc.left, rc.top + i, d);
        for (p, &a) in d.iter_mut().zip(g.iter()) {
            if a != 0 {
                *p = m.encode_rgb(blend_subpixel(m.decode(*p), text, a, ramp));
            }
        }
        dst.write(rc.left, rc.top + i, d);
    }
}

/// create_rop_masks_32: expands an 8x8 hatch into AND/XOR brush masks.
pub fn create_rop_masks(
    and: &Surface,
    xor: &Surface,
    bpp: i32,
    hatch: &[u8; 8],
    fg: &rop_mask,
    bg: &rop_mask,
) {
    for (y, &bits) in hatch.iter().enumerate() {
        let pick = |x: usize| bits & (0x80 >> x) != 0;
        let a: [u32; 8] = std::array::from_fn(|x| if pick(x) { fg.and } else { bg.and });
        let o: [u32; 8] = std::array::from_fn(|x| if pick(x) { fg.xor } else { bg.xor });
        and.write_px(y as i32, 0, bpp, &a);
        xor.write_px(y as i32, 0, bpp, &o);
    }
}

pub fn stretch_row(
    dst: &Dib,
    dst_start: &POINT,
    src: &Dib,
    src_start: &POINT,
    p: &stretch_params,
    mode: i32,
    keep_dst: bool,
) {
    let (mut dx, dy) = (dst_start.x, dst_start.y);
    let (mut sx, sy) = (src_start.x, src_start.y);
    let mut err = p.err_start;
    let copy = mode as u32 == STRETCH_DELETESCANS || !keep_dst;
    let rop = stretch_rop(mode);
    for _ in 0..p.length {
        let s = src.get(sx, sy);
        let v = if copy {
            s
        } else {
            rop2(rop, dst.get(dx, dy), s)
        };
        dst.set(dx, dy, v);
        dx += p.dst_inc;
        if err > 0 {
            sx += p.src_inc;
            err += p.err_add_1;
        } else {
            err += p.err_add_2;
        }
    }
}

pub fn shrink_row(
    dst: &Dib,
    dst_start: &POINT,
    src: &Dib,
    src_start: &POINT,
    p: &stretch_params,
    mode: i32,
    keep_dst: bool,
) {
    let (mut dx, dy) = (dst_start.x, dst_start.y);
    let (mut sx, sy) = (src_start.x, src_start.y);
    let mut err = p.err_start;
    let delete = mode as u32 == STRETCH_DELETESCANS;
    let rop = stretch_rop(mode);
    let init = if mode as u32 == STRETCH_ANDSCANS {
        !0
    } else {
        0
    };
    let mut new_pix = true;
    for _ in 0..p.length {
        let s = src.get(sx, sy);
        if delete {
            dst.set(dx, dy, s);
        } else {
            if new_pix && !keep_dst {
                dst.set(dx, dy, init);
            }
            dst.set(dx, dy, rop2(rop, dst.get(dx, dy), s));
            new_pix = false;
        }
        sx += p.src_inc;
        if err > 0 {
            dx += p.dst_inc;
            new_pix = true;
            err += p.err_add_1;
        } else {
            err += p.err_add_2;
        }
    }
}

/// The 1- and 4-bpp halftones clear a byte as they start writing it at its
/// first pixel, so the pixels after the last one written in that byte end
/// up zero. Does the same for row `y` after `w` pixels from 0.
fn zero_last_byte_tail(dst: &Dib, y: i32, w: i32) {
    if w <= 0 {
        return;
    }
    let per_byte = 8 / dst.info.bit_count;
    let last = dst.col(w - 1);
    let byte_start = last - last.rem_euclid(per_byte);
    let tail = byte_start + per_byte - (last + 1);
    if byte_start >= dst.col(0) && tail > 0 {
        dst.write(w, y, &vec![0; tail as usize]);
    }
}

fn bounding_rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    let mut r = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    if r.left > r.right {
        (r.left, r.right) = (r.right + 1, r.left + 1);
    }
    if r.top > r.bottom {
        (r.top, r.bottom) = (r.bottom + 1, r.top + 1);
    }
    r
}

fn intersect(a: &RECT, b: &RECT) -> RECT {
    RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    }
}

pub fn halftone(dst: &Dib, dc: &bitblt_coords, src: &Dib, sc: &bitblt_coords) {
    let (sm, dm) = (Masks::of(src.info), Masks::of(dst.info));
    halftone_with(
        dst,
        dc,
        src,
        sc,
        |p| sm.decode(p),
        |r, g, b| dm.encode(r, g, b),
    )
}

/// HALFTONE StretchBlt: bilinear filtering of `src` into `dst`. `to_rgb`
/// turns a source pixel into 0x00RRGGBB and `to_pixel` makes a destination
/// pixel from red, green and blue.
pub(crate) fn halftone_with(
    dst: &Dib,
    dc: &bitblt_coords,
    src: &Dib,
    sc: &bitblt_coords,
    to_rgb: impl Fn(u32) -> u32,
    to_pixel: impl Fn(u32, u32, u32) -> u32,
) {
    let src_rect = intersect(&bounding_rect(sc.x, sc.y, sc.width, sc.height), &sc.visrect);
    let dst_rect = intersect(&bounding_rect(dc.x, dc.y, dc.width, dc.height), &dc.visrect);
    let (dst_w, dst_h) = (width(&dst_rect), dst_rect.bottom - dst_rect.top);
    let (src_w, src_h) = (width(&src_rect), src_rect.bottom - src_rect.top);
    let mirrored_x = (dc.width < 0) != (sc.width < 0);
    let mirrored_y = (dc.height < 0) != (sc.height < 0);
    let start_x = if mirrored_x {
        src_rect.right - 1
    } else {
        src_rect.left
    };
    let start_y = if mirrored_y {
        src_rect.bottom - 1
    } else {
        src_rect.top
    };
    let inc_x = if mirrored_x {
        -(src_w as f32) / dst_w as f32
    } else {
        src_w as f32 / dst_w as f32
    };
    let inc_y = if mirrored_y {
        -(src_h as f32) / dst_h as f32
    } else {
        src_h as f32 / dst_h as f32
    };

    let clampf = |v: f32, lo: i32, hi: i32| (hi as f32).min(v).max(lo as f32);
    let chan = |p: u32, s: u32| ((to_rgb(p) >> s) & 0xff) as u8;
    let mut out = vec![0u32; dst_w.max(0) as usize];
    let mut fy = start_y as f32;
    for dy in 0..dst_h {
        fy = clampf(fy, src_rect.top, src_rect.bottom - 1);
        let y0 = fy as i32;
        let y1 = (y0 + 1).clamp(src_rect.top, src_rect.bottom - 1);
        let ddy = fy - y0 as f32;
        let mut fx = start_x as f32;
        for p in out.iter_mut() {
            fx = clampf(fx, src_rect.left, src_rect.right - 1);
            let x0 = fx as i32;
            let x1 = (x0 + 1).clamp(src_rect.left, src_rect.right - 1);
            let ddx = fx - x0 as f32;
            let (c00, c01) = (src.get(x0, y0), src.get(x1, y0));
            let (c10, c11) = (src.get(x0, y1), src.get(x1, y1));
            let ch = |s| {
                bilinear(
                    chan(c00, s),
                    chan(c01, s),
                    chan(c10, s),
                    chan(c11, s),
                    ddx,
                    ddy,
                ) as u32
            };
            *p = to_pixel(ch(16), ch(8), ch(0));
            fx += inc_x;
        }
        // The C code offsets the destination rectangle to the origin.
        dst.write(0, dy, &out);
        if dst.info.bit_count < 8 {
            zero_last_byte_tail(dst, dy, dst_w);
        }
        fy += inc_y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A top-down 32-bpp test DIB over `mem`.
    fn info(mem: &mut [u32], w: i32, h: i32, bpp: i32) -> dib_info {
        let stride = (w * bpp + 31) / 32 * 4;
        dib_info {
            bit_count: bpp,
            width: w,
            height: h,
            rect: RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            stride,
            bits: gdi_image_bits {
                ptr: mem.as_mut_ptr().cast(),
                ..Default::default()
            },
            red_mask: 0xff0000,
            green_mask: 0xff00,
            blue_mask: 0xff,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            red_len: 8,
            green_len: 8,
            blue_len: 8,
            ..Default::default()
        }
    }

    fn dib<'a>(i: &'a dib_info, colors: &'a [RGBQUAD]) -> Dib<'a> {
        Dib {
            info: i,
            surf: unsafe { Surface::new(i.bits.ptr.cast(), i.stride, i.height) },
            colors,
        }
    }

    fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }

    #[test]
    fn solid_and_xor() {
        let mut mem = vec![0x0101_0101u32; 16];
        let i = info(&mut mem, 4, 4, 32);
        solid_rects(&dib(&i, &[]), &[rect(1, 1, 3, 2)], 0xff, 0x10);
        assert_eq!(mem[5], 0x11);
        assert_eq!(mem[6], 0x11);
        assert_eq!(mem[4], 0x0101_0101);
        assert_eq!(mem[9], 0x0101_0101);
    }

    #[test]
    fn copy_onto_itself_overlapping() {
        // Shift a row right by one within the same bitmap, with a non-copy
        // rop, as BitBlt to itself does.
        let mut mem: Vec<u32> = (1..=4).collect();
        let i = info(&mut mem, 4, 1, 32);
        let d = dib(&i, &[]);
        copy_rect(
            &d,
            &rect(1, 0, 4, 1),
            &d,
            &POINT { x: 0, y: 0 },
            R2_XORPEN,
            OVERLAP_RIGHT,
        );
        assert_eq!(mem, vec![1, 2 ^ 1, 3 ^ 2, 4 ^ 3]);
    }

    #[test]
    fn convert_from_1bpp_with_rect_offset() {
        let mut dst = vec![0u32; 6];
        let di = info(&mut dst, 6, 1, 32);
        // 1 bpp source: bits 1,0,1,1,0,0,1,0 then 1...; visible from pixel 1.
        let mut src = vec![u32::from_le_bytes([0b1011_0010, 0b1000_0000, 0, 0])];
        let mut si = info(&mut src, 16, 1, 1);
        si.rect.left = 1;
        let table = [
            RGBQUAD {
                rgbBlue: 1,
                ..Default::default()
            },
            RGBQUAD {
                rgbRed: 2,
                ..Default::default()
            },
        ];
        convert_to(&dib(&di, &[]), &dib(&si, &table), &rect(0, 0, 4, 1));
        assert_eq!(dst, vec![1, 0x20000, 0x20000, 1, 0, 0]);
    }

    #[test]
    fn solid_rects_at_24_and_16_bpp() {
        // 24 bpp: 3 pixels in a 12-byte row; fill the middle one.
        let mut mem = vec![0x0101_0101u32; 3];
        let i = info(&mut mem, 3, 1, 24);
        solid_rects(&dib(&i, &[]), &[rect(1, 0, 2, 1)], 0, 0xff_aabbcc);
        let bytes: Vec<u8> = mem.iter().flat_map(|p| p.to_le_bytes()).collect();
        assert_eq!(&bytes[..9], &[1, 1, 1, 0xcc, 0xbb, 0xaa, 1, 1, 1]);
        // 16 bpp: AND/XOR touches only its own two bytes.
        let mut mem = vec![0x0101_0101u32; 1];
        let i = info(&mut mem, 2, 1, 16);
        solid_rects(&dib(&i, &[]), &[rect(1, 0, 2, 1)], 0xff00, 0x10);
        assert_eq!(mem[0], 0x0110_0101);
    }

    #[test]
    fn gradient_555_dithers_like_c() {
        let mut mem = vec![0u32; 2];
        let mut i = info(&mut mem, 4, 1, 16);
        (i.red_mask, i.green_mask, i.blue_mask) = (0x7c00, 0x03e0, 0x001f);
        (i.red_shift, i.green_shift, i.blue_shift) = (10, 5, 0);
        (i.red_len, i.green_len, i.blue_len) = (5, 5, 5);
        let v = [
            TRIVERTEX {
                x: 0,
                y: 0,
                Red: 0x8000,
                ..Default::default()
            },
            TRIVERTEX {
                x: 4,
                y: 1,
                Red: 0x8000,
                ..Default::default()
            },
        ];
        assert!(gradient_rect_dither(
            &dib(&i, &[]),
            &rect(0, 0, 4, 1),
            &v,
            GRADIENT_FILL_RECT_H
        ));
        // Red 0x8000 is 256 in 7.x fixed point; bayer row 0 is 0, 8, 2, 10,
        // so (256 + d) / 16 is 16 everywhere but x = 1 and 3: 16 too.
        let px: Vec<u32> = mem.iter().flat_map(|p| [p & 0xffff, p >> 16]).collect();
        assert!(px.iter().all(|&p| p == 16 << 10), "{px:x?}");
    }

    #[test]
    fn out_of_bounds_panics_instead_of_writing() {
        let mut mem = vec![0u32; 4];
        let i = info(&mut mem, 2, 2, 32);
        let r = std::panic::catch_unwind(|| solid_rects(&dib(&i, &[]), &[rect(0, 0, 2, 3)], 0, 1));
        assert!(r.is_err());
    }
}
