//! Glyph outlines in FreeType's point/tag form (26.6 coordinates), built from
//! skrifa's pen output, and the outline operations the backend needs:
//! transform, embolden, control box, and the GetGlyphOutline serializations.

use crate::consts::*;
use crate::fixed::{self, mul_div, mul_fix, vector_transform, Matrix, Pos, Vector};
use crate::sys::{POINTFX, TTPOLYCURVE, TTPOLYGONHEADER};
use skrifa::outline::OutlinePen;

pub const TAG_ON: u8 = 1;
pub const TAG_CONIC: u8 = 0;
pub const TAG_CUBIC: u8 = 2;

#[derive(Clone, Debug, Default)]
pub struct Outline {
    pub points: Vec<Vector>,
    pub tags: Vec<u8>,
    /// Index of the last point of each contour, like FT_Outline.contours.
    pub contours: Vec<usize>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BBox {
    pub x_min: Pos,
    pub y_min: Pos,
    pub x_max: Pos,
    pub y_max: Pos,
}

impl Outline {
    pub fn is_on(&self, i: usize) -> bool {
        self.tags[i] & TAG_ON != 0
    }

    /// FT_Outline_Get_CBox: the box around every point, control points included.
    pub fn cbox(&self) -> BBox {
        let mut it = self.points.iter();
        let Some(first) = it.next() else {
            return BBox::default();
        };
        let mut b = BBox {
            x_min: first.x,
            y_min: first.y,
            x_max: first.x,
            y_max: first.y,
        };
        for p in it {
            b.x_min = b.x_min.min(p.x);
            b.x_max = b.x_max.max(p.x);
            b.y_min = b.y_min.min(p.y);
            b.y_max = b.y_max.max(p.y);
        }
        b
    }

    pub fn transform(&mut self, m: &Matrix) {
        for p in &mut self.points {
            vector_transform(p, m);
        }
    }

    pub fn translate(&mut self, dx: Pos, dy: Pos) {
        for p in &mut self.points {
            p.x += dx;
            p.y += dy;
        }
    }

    /// FT_Outline_Get_Orientation: 1 for TrueType (clockwise), -1 for
    /// PostScript, 0 when it cannot be decided.
    fn orientation(&self) -> i32 {
        let mut area: i128 = 0;
        let mut first = 0;
        for &last in &self.contours {
            if last < first {
                continue;
            }
            let mut prev = self.points[last];
            for p in &self.points[first..=last] {
                area += (p.y - prev.y) as i128 * (p.x + prev.x) as i128;
                prev = *p;
            }
            first = last + 1;
        }
        /* FreeType: area > 0 is PostScript (counter-clockwise), area < 0 is TrueType */
        match area.signum() {
            1 => -1,
            -1 => 1,
            _ => 0,
        }
    }

    /// FT_Outline_EmboldenXY, ported from FreeType's ftoutln.c.
    pub fn embolden(&mut self, strength: Pos) -> bool {
        let (xstrength, ystrength) = (strength / 2, strength / 2);
        if xstrength == 0 && ystrength == 0 {
            return true;
        }
        let orientation = self.orientation();
        if orientation == 0 {
            return self.contours.is_empty();
        }
        let truetype = orientation == 1;
        let mut first = 0usize;
        for &last in &self.contours.clone() {
            if last < first {
                continue;
            }
            let pts = &mut self.points;
            let (mut inv, mut anchor) = (Vector::default(), Vector::default());
            let (mut l_in, mut l_anchor): (i64, i64) = (0, 0);
            let mut i = last;
            let mut j = first;
            let mut k: isize = -1;
            while j != i && i as isize != k {
                let (out, l_out);
                if j as isize != k {
                    let mut o = Vector::new(pts[j].x - pts[i].x, pts[j].y - pts[i].y);
                    let l = norm_len(&mut o);
                    if l == 0 {
                        j = if j < last { j + 1 } else { first };
                        continue;
                    }
                    out = o;
                    l_out = l;
                } else {
                    out = anchor;
                    l_out = l_anchor;
                }
                if l_in != 0 {
                    if k < 0 {
                        k = i as isize;
                        anchor = inv;
                        l_anchor = l_in;
                    }
                    let mut d = mul_fix(inv.x, out.x) + mul_fix(inv.y, out.y);
                    let mut shift = Vector::default();
                    if d > -0xF000 {
                        d += 0x10000;
                        shift.x = inv.y + out.y;
                        shift.y = inv.x + out.x;
                        if truetype {
                            shift.x = -shift.x;
                        } else {
                            shift.y = -shift.y;
                        }
                        let mut q = mul_fix(out.x, inv.y) - mul_fix(out.y, inv.x);
                        if truetype {
                            q = -q;
                        }
                        let l = l_in.min(l_out);
                        shift.x = if mul_fix(xstrength, q) <= mul_fix(l, d) {
                            mul_div(shift.x, xstrength, d)
                        } else {
                            mul_div(shift.x, l, q)
                        };
                        shift.y = if mul_fix(ystrength, q) <= mul_fix(l, d) {
                            mul_div(shift.y, ystrength, d)
                        } else {
                            mul_div(shift.y, l, q)
                        };
                    }
                    while i != j {
                        pts[i].x += xstrength + shift.x;
                        pts[i].y += ystrength + shift.y;
                        i = if i < last { i + 1 } else { first };
                    }
                } else {
                    i = j;
                }
                inv = out;
                l_in = l_out;
                j = if j < last { j + 1 } else { first };
            }
            first = last + 1;
        }
        true
    }

    /// Path commands for the rasterizer, in pixels, decomposed the way
    /// FT_Outline_Decompose does (implied on-curve points between conics).
    pub fn to_zeno(&self, dx: Pos, dy: Pos, sx: f32, sy: f32) -> Vec<zeno::Command> {
        use zeno::{Command, Point};
        let pt =
            |v: Vector| Point::new((v.x + dx) as f32 / 64.0 * sx, (v.y + dy) as f32 / 64.0 * sy);
        let mid = |a: Vector, b: Vector| Vector::new((a.x + b.x) / 2, (a.y + b.y) / 2);
        let mut cmds = Vec::new();
        let mut first = 0usize;
        for &last in &self.contours {
            if last < first {
                continue;
            }
            let n = last - first + 1;
            let p = |i: usize| self.points[first + i % n];
            let on = |i: usize| self.tags[first + i % n] & TAG_ON != 0;
            let cubic = |i: usize| self.tags[first + i % n] & TAG_CUBIC != 0;
            /* find a starting on-curve point; synthesize one if there is none */
            let (start, start_idx) = if on(0) {
                (p(0), 0)
            } else if on(n - 1) {
                (p(n - 1), n - 1)
            } else {
                (mid(p(n - 1), p(0)), n - 1)
            };
            cmds.push(Command::MoveTo(pt(start)));
            let mut i = start_idx + 1;
            let end = start_idx + n;
            while i <= end {
                if on(i) {
                    cmds.push(Command::LineTo(pt(p(i))));
                    i += 1;
                } else if cubic(i) {
                    let c1 = p(i);
                    let c2 = p(i + 1);
                    let to = if i + 2 <= end { p(i + 2) } else { start };
                    cmds.push(Command::CurveTo(pt(c1), pt(c2), pt(to)));
                    i += 3;
                } else {
                    let c = p(i);
                    let to = if i + 1 > end {
                        start
                    } else if on(i + 1) {
                        p(i + 1)
                    } else {
                        mid(c, p(i + 1))
                    };
                    cmds.push(Command::QuadTo(pt(c), pt(to)));
                    i += if i < end && on(i + 1) { 2 } else { 1 };
                }
            }
            cmds.push(Command::Close);
            first = last + 1;
        }
        cmds
    }
}

/// FT_Vector_NormLen: normalizes `v` to 16.16 unit length, returns its length.
fn norm_len(v: &mut Vector) -> i64 {
    let len = (v.x as f64).hypot(v.y as f64);
    if len == 0.0 {
        return 0;
    }
    v.x = (v.x as f64 / len * 65536.0).round() as i64;
    v.y = (v.y as f64 / len * 65536.0).round() as i64;
    len.round() as i64
}

/// Collects skrifa pen output back into an FT_Outline-like point list.
#[derive(Default)]
pub struct OutlineBuilder {
    pub outline: Outline,
    contour_start: usize,
    open: bool,
}

fn to26_6(v: f32) -> Pos {
    (v as f64 * 64.0).round() as Pos
}

impl OutlineBuilder {
    fn push(&mut self, x: f32, y: f32, tag: u8) {
        self.outline.points.push(Vector::new(to26_6(x), to26_6(y)));
        self.outline.tags.push(tag);
    }

    fn finish_contour(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        let o = &mut self.outline;
        let s = self.contour_start;
        /* the pen closes back onto the start point; FreeType does not store it twice */
        if o.points.len() > s + 1
            && o.points.last() == Some(&o.points[s])
            && *o.tags.last().unwrap() & TAG_ON != 0
        {
            o.points.pop();
            o.tags.pop();
        }
        /* drop the on-curve points the pen synthesized between two conic controls */
        let n = o.points.len() - s;
        if n >= 3 {
            let mut keep = vec![true; n];
            for i in 0..n {
                let (pi, ni) = ((i + n - 1) % n, (i + 1) % n);
                if o.tags[s + i] & TAG_ON != 0
                    && o.tags[s + pi] == TAG_CONIC
                    && o.tags[s + ni] == TAG_CONIC
                    && keep[pi]
                {
                    let (a, b) = (o.points[s + pi], o.points[s + ni]);
                    if o.points[s + i] == Vector::new((a.x + b.x) / 2, (a.y + b.y) / 2) {
                        keep[i] = false;
                    }
                }
            }
            let mut idx = 0;
            o.points.retain(|_| {
                let r = idx < s || keep[idx - s];
                idx += 1;
                r
            });
            idx = 0;
            o.tags.retain(|_| {
                let r = idx < s || keep[idx - s];
                idx += 1;
                r
            });
        }
        if o.points.len() > s {
            o.contours.push(o.points.len() - 1);
        }
    }

    pub fn finish(mut self) -> Outline {
        self.finish_contour();
        self.outline
    }
}

impl OutlinePen for OutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_contour();
        self.contour_start = self.outline.points.len();
        self.open = true;
        self.push(x, y, TAG_ON);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(x, y, TAG_ON);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.push(cx0, cy0, TAG_CONIC);
        self.push(x, y, TAG_ON);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.push(cx0, cy0, TAG_CUBIC);
        self.push(cx1, cy1, TAG_CUBIC);
        self.push(x, y, TAG_ON);
    }
    fn close(&mut self) {
        self.finish_contour();
    }
}

/// FTVectorToPOINTFX
fn to_pointfx(v: Vector) -> POINTFX {
    let mut pt = POINTFX::default();
    pt.x.value = (v.x >> 6) as i16;
    let fx = ((v.x & 0x3f) << 10) as u16;
    pt.x.fract = fx | ((fx >> 6) | (fx >> 12));
    pt.y.value = (v.y >> 6) as i16;
    let fy = ((v.y & 0x3f) << 10) as u16;
    pt.y.fract = fy | ((fy >> 6) | (fy >> 12));
    pt
}

const HEADER_SIZE: usize = std::mem::size_of::<TTPOLYGONHEADER>();
const CURVE_SIZE: usize = std::mem::size_of::<TTPOLYCURVE>();
const POINTFX_SIZE: usize = std::mem::size_of::<POINTFX>();

/// Writes GetGlyphOutline records into `buf` (or only sizes them when `buf` is None).
struct OutlineWriter<'a> {
    buf: Option<&'a mut [u8]>,
    needed: usize,
}

impl OutlineWriter<'_> {
    fn write_at<T: Copy>(&mut self, offset: usize, value: T) {
        if let Some(buf) = self.buf.as_deref_mut() {
            let size = std::mem::size_of::<T>();
            if offset + size <= buf.len() {
                unsafe { std::ptr::write_unaligned(buf.as_mut_ptr().add(offset) as *mut T, value) }
            }
        }
    }
    fn begin_polygon(&mut self, start: Vector) -> usize {
        let at = self.needed;
        /* TTPOLYGONHEADER: cb, dwType, pfxStart */
        self.write_at(at + 4, TT_POLYGON_TYPE);
        self.write_at(at + 8, to_pointfx(start));
        self.needed += HEADER_SIZE;
        at
    }
    fn end_polygon(&mut self, at: usize) {
        let cb = (self.needed - at) as u32;
        self.write_at(at, cb);
    }
    fn curve(&mut self, kind: u16, pts: &[Vector]) {
        let at = self.needed;
        self.write_at(at, kind);
        self.write_at(at + 2, pts.len() as u16);
        for (n, p) in pts.iter().enumerate() {
            self.write_at(at + 4 + n * POINTFX_SIZE, to_pointfx(*p));
        }
        self.needed += CURVE_SIZE + (pts.len().max(1) - 1) * POINTFX_SIZE;
    }
}

/// get_native_glyph_outline
pub fn native_outline(outline: &Outline, buf: Option<&mut [u8]>) -> usize {
    let mut w = OutlineWriter { buf, needed: 0 };
    let mut point = 0usize;
    for &last in &outline.contours {
        if point == last {
            point += 1;
            continue;
        }
        let first_pt = point;
        let at = w.begin_polygon(outline.points[point]);
        point += 1;
        while point <= last {
            let kind = if outline.is_on(point) {
                TT_PRIM_LINE
            } else {
                TT_PRIM_QSPLINE
            };
            let mut pts = Vec::new();
            loop {
                pts.push(outline.points[point]);
                point += 1;
                if !(point <= last && outline.is_on(point) == outline.is_on(point - 1)) {
                    break;
                }
            }
            if point > last && !outline.is_on(point - 1) {
                pts.push(outline.points[first_pt]);
            } else if point <= last && outline.is_on(point) {
                pts.push(outline.points[point]);
                point += 1;
            }
            w.curve(kind, &pts);
        }
        w.end_polygon(at);
    }
    w.needed
}

/// get_bezier_glyph_outline: quadratic splines converted to cubics.
pub fn bezier_outline(outline: &Outline, buf: Option<&mut [u8]>) -> usize {
    let mut w = OutlineWriter { buf, needed: 0 };
    let mut point = 0usize;
    for &last in &outline.contours {
        let first_pt = point;
        let at = w.begin_polygon(outline.points[point]);
        point += 1;
        while point <= last {
            let kind = if outline.is_on(point) {
                TT_PRIM_LINE
            } else {
                TT_PRIM_CSPLINE
            };
            let mut pts = Vec::new();
            loop {
                if kind == TT_PRIM_LINE {
                    pts.push(outline.points[point]);
                    point += 1;
                } else {
                    let p = outline.points[point];
                    let mut c0 = outline.points[point - 1];
                    if !outline.is_on(point - 1) {
                        c0.x = (c0.x + p.x + 1) >> 1;
                        c0.y = (c0.y + p.y + 1) >> 1;
                    }
                    let mut c3;
                    if point + 1 > last {
                        c3 = outline.points[first_pt];
                    } else {
                        c3 = outline.points[point + 1];
                        if !outline.is_on(point + 1) {
                            c3.x = (c3.x + p.x + 1) >> 1;
                            c3.y = (c3.y + p.y + 1) >> 1;
                        }
                    }
                    let base = Vector::new((2 * p.x + 1) / 3, (2 * p.y + 1) / 3);
                    let c1 = Vector::new(base.x + (c0.x + 1) / 3, base.y + (c0.y + 1) / 3);
                    let c2 = Vector::new(base.x + (c3.x + 1) / 3, base.y + (c3.y + 1) / 3);
                    pts.extend([c1, c2, c3]);
                    point += 1;
                }
                if !(point <= last && outline.is_on(point) == outline.is_on(point - 1)) {
                    break;
                }
            }
            if point <= last && outline.is_on(point) {
                point += 1;
            }
            w.curve(kind, &pts);
        }
        w.end_polygon(at);
    }
    w.needed
}

#[allow(dead_code)]
pub fn transform_bbox_corners(m: &Matrix, v: Vector) -> Vector {
    let mut v = v;
    fixed::vector_transform(&mut v, m);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Outline {
        /* clockwise (TrueType) 10px square */
        Outline {
            points: vec![
                Vector::new(0, 0),
                Vector::new(0, 640),
                Vector::new(640, 640),
                Vector::new(640, 0),
            ],
            tags: vec![TAG_ON; 4],
            contours: vec![3],
        }
    }

    #[test]
    fn cbox_and_orientation() {
        let o = square();
        assert_eq!(
            o.cbox(),
            BBox {
                x_min: 0,
                y_min: 0,
                x_max: 640,
                y_max: 640
            }
        );
        assert_eq!(o.orientation(), 1);
    }

    #[test]
    fn embolden_grows_square() {
        let mut o = square();
        assert!(o.embolden(64));
        let b = o.cbox();
        assert_eq!(b.x_max - b.x_min, 640 + 64);
        assert_eq!(b.y_max - b.y_min, 640 + 64);
    }

    #[test]
    fn builder_drops_implied_points_and_closing_duplicate() {
        let mut b = OutlineBuilder::default();
        /* two conic controls with an implied on-curve midpoint between them */
        b.move_to(0.0, 0.0);
        b.quad_to(0.0, 10.0, 5.0, 10.0);
        b.quad_to(10.0, 10.0, 10.0, 0.0);
        b.line_to(0.0, 0.0);
        b.close();
        let o = b.finish();
        assert_eq!(o.contours, vec![o.points.len() - 1]);
        assert_eq!(o.tags, vec![TAG_ON, TAG_CONIC, TAG_CONIC, TAG_ON]);
    }

    #[test]
    fn native_outline_of_square() {
        let o = square();
        let n = native_outline(&o, None);
        /* one header and one line curve with three points */
        assert_eq!(n, HEADER_SIZE + CURVE_SIZE + 2 * POINTFX_SIZE);
        let mut buf = vec![0u8; n];
        assert_eq!(native_outline(&o, Some(&mut buf)), n);
        let h = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const TTPOLYGONHEADER) };
        assert_eq!(h.dwType, TT_POLYGON_TYPE);
        assert_eq!(h.cb as usize, n);
    }
}
