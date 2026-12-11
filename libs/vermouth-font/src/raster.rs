//! Rasterizers. Antialiased coverage comes from zeno (exact area coverage,
//! like FreeType's smooth rasterizer). Monochrome uses pixel-center sampling
//! with simple dropout control, like FreeType's ftraster. LCD output is a
//! 3x-oversampled coverage pass followed by FreeType's default FIR filter.

use crate::outline::Outline;
use zeno::{Command, Mask, Origin, Point};

/// Coverage (0..=255) of `outline`, already positioned with its box at the
/// origin, into a `width` x `height` buffer with rows `pitch` bytes apart.
pub fn render_gray(outline: &Outline, width: usize, height: usize, pitch: usize, buf: &mut [u8]) {
    render_gray_scaled(outline, 0, 0, 1.0, 1.0, width, height, pitch, buf)
}

#[allow(clippy::too_many_arguments)]
fn render_gray_scaled(
    outline: &Outline,
    dx: i64,
    dy: i64,
    sx: f32,
    sy: f32,
    width: usize,
    height: usize,
    pitch: usize,
    buf: &mut [u8],
) {
    if width == 0 || height == 0 {
        return;
    }
    let cmds = outline.to_zeno(dx, dy, sx, sy);
    Mask::new(&cmds)
        .size(width as u32, height as u32)
        .origin(Origin::BottomLeft)
        .render_into(buf, Some(pitch));
}

/// 1-bit bitmap, most significant bit first, like FT_PIXEL_MODE_MONO.
pub fn render_mono(outline: &Outline, width: usize, height: usize, pitch: usize, buf: &mut [u8]) {
    let edges = flatten(&outline.to_zeno(0, 0, 1.0, 1.0));
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for row in 0..height {
        let yc = height as f32 - row as f32 - 0.5;
        crossings.clear();
        for &(a, b) in &edges {
            let (dir, lo, hi) = if a.y < b.y { (1, a, b) } else { (-1, b, a) };
            if a.y == b.y || yc < lo.y || yc >= hi.y {
                continue;
            }
            let x = lo.x + (yc - lo.y) * (hi.x - lo.x) / (hi.y - lo.y);
            crossings.push((x, dir));
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        let line = &mut buf[row * pitch..row * pitch + pitch];
        let mut winding = 0;
        let mut start = 0.0f32;
        for &(x, dir) in &crossings {
            let was_inside = winding != 0;
            winding += dir;
            if !was_inside && winding != 0 {
                start = x;
            } else if was_inside && winding == 0 {
                fill_span(line, width, start, x);
            }
        }
    }
}

fn fill_span(line: &mut [u8], width: usize, start: f32, end: f32) {
    let from = (start - 0.5).ceil().max(0.0) as usize;
    let to = ((end - 0.5).ceil().max(0.0) as usize).min(width);
    if from < to {
        for c in from..to {
            line[c >> 3] |= 0x80 >> (c & 7);
        }
    } else if end > start {
        /* dropout: the span covers no pixel center, keep the nearest pixel */
        let c = (((start + end) / 2.0).floor().max(0.0) as usize).min(width.saturating_sub(1));
        if width > 0 {
            line[c >> 3] |= 0x80 >> (c & 7);
        }
    }
}

/// Subpixel coverage for LCD rendering. Returns per-subpixel values, already
/// filtered, laid out as `width * 3` per row (horizontal) or `height * 3`
/// rows of `width` (vertical). The outline is positioned in the destination
/// frame (its box starts at the origin of the padded bitmap).
pub fn render_lcd(outline: &Outline, width: usize, height: usize, horizontal: bool) -> Vec<u8> {
    let (w, h) = if horizontal {
        (width * 3, height)
    } else {
        (width, height * 3)
    };
    let mut cov = vec![0u8; w * h];
    let (sx, sy) = if horizontal { (3.0, 1.0) } else { (1.0, 3.0) };
    render_gray_scaled(outline, 0, 0, sx, sy, w, h, w, &mut cov);
    lcd_filter(&mut cov, w, h, horizontal);
    cov
}

/// FT_LCD_FILTER_DEFAULT
const LCD_WEIGHTS: [u32; 5] = [0x08, 0x4D, 0x56, 0x4D, 0x08];

fn lcd_filter(cov: &mut [u8], w: usize, h: usize, horizontal: bool) {
    let get = |src: &[u8], i: isize, n: usize, stride: usize, base: usize| -> u32 {
        if i < 0 || i as usize >= n {
            0
        } else {
            src[base + i as usize * stride] as u32
        }
    };
    let src = cov.to_vec();
    let (lines, n, stride, line_step) = if horizontal {
        (h, w, 1, w)
    } else {
        (w, h, w, 1)
    };
    for line in 0..lines {
        let base = line * line_step;
        for i in 0..n {
            let mut sum = 0u32;
            for (k, wgt) in LCD_WEIGHTS.iter().enumerate() {
                sum += wgt * get(&src, i as isize + k as isize - 2, n, stride, base);
            }
            cov[base + i * stride] = (sum >> 8).min(255) as u8;
        }
    }
}

/// Flattens path commands into line segments, in pixels.
fn flatten(cmds: &[Command]) -> Vec<(Point, Point)> {
    const TOLERANCE: f32 = 0.05;
    let mut edges = Vec::new();
    let mut cur = Point::new(0.0, 0.0);
    let mut start = cur;
    let seg_count = |len: f32| ((len / TOLERANCE).sqrt().ceil() as usize).clamp(1, 64);
    for cmd in cmds {
        match *cmd {
            Command::MoveTo(p) => {
                cur = p;
                start = p;
            }
            Command::LineTo(p) => {
                edges.push((cur, p));
                cur = p;
            }
            Command::QuadTo(c, p) => {
                let n = seg_count(dist(cur, c) + dist(c, p));
                let p0 = cur;
                for i in 1..=n {
                    let t = i as f32 / n as f32;
                    let mt = 1.0 - t;
                    let q = Point::new(
                        mt * mt * p0.x + 2.0 * mt * t * c.x + t * t * p.x,
                        mt * mt * p0.y + 2.0 * mt * t * c.y + t * t * p.y,
                    );
                    edges.push((cur, q));
                    cur = q;
                }
            }
            Command::CurveTo(c1, c2, p) => {
                let n = seg_count(dist(cur, c1) + dist(c1, c2) + dist(c2, p));
                let p0 = cur;
                for i in 1..=n {
                    let t = i as f32 / n as f32;
                    let mt = 1.0 - t;
                    let (a, b, c, d) =
                        (mt * mt * mt, 3.0 * mt * mt * t, 3.0 * mt * t * t, t * t * t);
                    let q = Point::new(
                        a * p0.x + b * c1.x + c * c2.x + d * p.x,
                        a * p0.y + b * c1.y + c * c2.y + d * p.y,
                    );
                    edges.push((cur, q));
                    cur = q;
                }
            }
            Command::Close => {
                if cur != start {
                    edges.push((cur, start));
                }
                cur = start;
            }
        }
    }
    edges
}

fn dist(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::Vector;
    use crate::outline::TAG_ON;

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Outline {
        Outline {
            points: vec![
                Vector::new(x0, y0),
                Vector::new(x0, y1),
                Vector::new(x1, y1),
                Vector::new(x1, y0),
            ],
            tags: vec![TAG_ON; 4],
            contours: vec![3],
        }
    }

    #[test]
    fn gray_full_and_half_coverage() {
        /* 2x2 px box, left column fully covered, right column half covered */
        let o = rect(0, 0, 96, 128);
        let mut buf = vec![0u8; 4];
        render_gray(&o, 2, 2, 2, &mut buf);
        assert!(buf[0] >= 254 && buf[2] >= 254, "{buf:?}");
        assert!((120..=136).contains(&buf[1]), "{buf:?}");
    }

    #[test]
    fn mono_uses_pixel_centers_and_rows_top_down() {
        /* covers the bottom row only */
        let o = rect(0, 0, 128, 64);
        let mut buf = vec![0u8; 2 * 4];
        render_mono(&o, 2, 2, 4, &mut buf);
        assert_eq!(buf[0], 0);
        assert_eq!(buf[4], 0xC0);
    }

    #[test]
    fn mono_dropout_keeps_thin_stem() {
        /* a 0.3px wide stem between pixel centers */
        let o = rect(10, 0, 29, 64);
        let mut buf = vec![0u8; 1];
        render_mono(&o, 1, 1, 1, &mut buf);
        assert_eq!(buf[0], 0x80);
    }
}
